/*
 * SPDX-FileCopyrightText: Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
 * SPDX-License-Identifier: Apache-2.0
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 * http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

//! The UEFI settings profile a tenant picks at instance creation, resolved
//! into the copy the instance holds until its release completes.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use carbide_uuid::instance::InstanceId;
use carbide_uuid::machine::HostMachineId;
use model::instance::uefi_settings::InstanceUefiSettings;
use model::machine::ManagedHostStateSnapshot;
use model::site_explorer::{ExploredEndpoint, is_unidentified_hardware_class};
use model::uefi_settings::{UefiSettingsBaseline, UefiSettingsProfile};
use serde_json::Value;
use sqlx::PgConnection;

use crate::CarbideError;
use crate::api::Api;
use crate::cfg::file::BmcBackend;
use crate::handlers::uefi_settings_baseline::{ClassEndpoint, endpoint_drivers};
use crate::handlers::uefi_settings_profile::{attribute_names, common_settings, mapped_attributes};

/// One instance that asks for a UEFI settings profile.
pub(crate) struct ProfileRequest<'a> {
    pub(crate) instance_id: InstanceId,
    pub(crate) profile: &'a str,
    pub(crate) host: &'a ManagedHostStateSnapshot,
}

/// Resolves each request's profile for its host, refusing a profile NICo
/// could not write there or release could not undo. Locks each hardware
/// class's baseline against updates until the transaction ends, in class
/// order, so a baseline update sees every copy made from it.
pub(crate) async fn resolve(
    api: &Api,
    txn: &mut PgConnection,
    requests: &[ProfileRequest<'_>],
) -> Result<HashMap<InstanceId, InstanceUefiSettings>, CarbideError> {
    if requests.is_empty() {
        return Ok(HashMap::new());
    }
    if !matches!(api.runtime_config.bmc_backend, BmcBackend::Drivers) {
        return Err(CarbideError::FailedPrecondition(format!(
            "UEFI settings profile '{}' cannot be applied on this site: it uses the libredfish \
             BMC backend; set bmc_backend = \"drivers\", or create the instance without a profile",
            requests[0].profile
        )));
    }

    let mut hosts = Vec::with_capacity(requests.len());
    for request in requests {
        let endpoint = host_endpoint(txn, request).await?;
        hosts.push((request, endpoint));
    }

    let classes: BTreeSet<&str> = hosts
        .iter()
        .map(|(_, (_, hardware_class))| hardware_class.as_str())
        .collect();
    let mut baselines = HashMap::new();
    for hardware_class in classes {
        let baseline = db::uefi_settings_baseline::find_for_share(txn, hardware_class).await?;
        baselines.insert(hardware_class.to_string(), baseline);
    }

    let mut profiles: HashMap<&str, UefiSettingsProfile> = HashMap::new();
    let mut resolved = HashMap::with_capacity(requests.len());
    for (request, (endpoint, hardware_class)) in hosts {
        if !profiles.contains_key(request.profile) {
            let profile = db::uefi_settings_profile::find(&mut *txn, request.profile)
                .await?
                .ok_or_else(|| {
                    CarbideError::FailedPrecondition(format!(
                        "UEFI settings profile '{}' does not exist; `nico-admin-cli \
                         uefi-settings profile list` shows the profiles",
                        request.profile
                    ))
                })?;
            profiles.insert(request.profile, profile);
        }
        let profile = &profiles[request.profile];
        let baseline = baselines.get(&hardware_class).and_then(Option::as_ref);
        let settings = for_host(
            api,
            request.host.host_snapshot.id,
            &endpoint,
            &hardware_class,
            profile,
            baseline,
        )?;
        resolved.insert(request.instance_id, settings);
    }
    Ok(resolved)
}

async fn host_endpoint(
    txn: &mut PgConnection,
    request: &ProfileRequest<'_>,
) -> Result<(ExploredEndpoint, String), CarbideError> {
    let machine_id = request.host.host_snapshot.id;
    let unknown_class = || {
        CarbideError::FailedPrecondition(format!(
            "machine {machine_id} has no recorded hardware class, so NICo cannot check UEFI \
             settings profile '{}' against it; explore its BMC again, or create the instance \
             without a profile",
            request.profile
        ))
    };
    let address = request
        .host
        .host_snapshot
        .status
        .bmc_info
        .ip
        .ok_or_else(unknown_class)?;
    let endpoint = db::explored_endpoints::find_by_ips(&mut *txn, vec![address])
        .await?
        .pop()
        .ok_or_else(unknown_class)?;
    let hardware_class = endpoint
        .report
        .hardware_class
        .clone()
        .filter(|hardware_class| !is_unidentified_hardware_class(hardware_class))
        .ok_or_else(unknown_class)?;
    Ok((endpoint, hardware_class))
}

fn for_host(
    api: &Api,
    machine_id: HostMachineId,
    endpoint: &ExploredEndpoint,
    hardware_class: &str,
    profile: &UefiSettingsProfile,
    baseline: Option<&UefiSettingsBaseline>,
) -> Result<InstanceUefiSettings, CarbideError> {
    let refused = |reason: String| {
        CarbideError::FailedPrecondition(format!(
            "UEFI settings profile '{}' cannot be applied to machine {machine_id}: {reason}",
            profile.name
        ))
    };
    let reason = |error: CarbideError| match error {
        CarbideError::InvalidArgument(reason) | CarbideError::FailedPrecondition(reason) => {
            refused(reason)
        }
        error => error,
    };

    if !profile
        .hardware_classes
        .iter()
        .any(|class| class == hardware_class)
    {
        return Err(refused(format!(
            "it does not support the machine's hardware class '{hardware_class}'; pick a profile \
             that lists '{hardware_class}', or add '{hardware_class}' to '{}'",
            profile.name
        )));
    }
    let Some(baseline) = baseline else {
        return Err(refused(format!(
            "hardware class '{hardware_class}' has no UEFI settings baseline, so release could \
             not put back what the profile changes; create a baseline for '{hardware_class}' \
             first"
        )));
    };
    let Some(drivers) = endpoint_drivers(api, hardware_class, endpoint).map_err(reason)? else {
        return Err(refused(format!(
            "its BMC {} reports no service root, so NICo cannot tell which BIOS driver writes \
             its settings; explore its BMC again",
            endpoint.address
        )));
    };
    let common = common_settings(&profile.settings).map_err(reason)?;
    mapped_attributes(hardware_class, &common, std::slice::from_ref(&drivers)).map_err(reason)?;

    let attributes =
        vendor_attributes(hardware_class, &drivers, &common, baseline).map_err(refused)?;
    Ok(InstanceUefiSettings {
        hardware_class: hardware_class.to_string(),
        baseline_version: baseline.version,
        baseline: baseline.settings.clone(),
        profile: profile.name.clone(),
        profile_version: profile.version,
        profile_settings: profile.settings.clone(),
        attributes,
    })
}

fn vendor_attributes(
    hardware_class: &str,
    drivers: &ClassEndpoint,
    common: &[(bmc_platform::CommonBiosSetting, &Value)],
    baseline: &UefiSettingsBaseline,
) -> Result<BTreeMap<String, Value>, String> {
    let mappings = drivers.mappings.unwrap_or_default();
    let mut attributes = BTreeMap::new();
    for (setting, value) in common {
        let Some((mapping, attribute_value)) = mappings
            .iter()
            .filter(|mapping| mapping.setting == *setting)
            .find_map(|mapping| Some((mapping, mapping.attribute_value(value)?)))
        else {
            return Err(format!(
                "BIOS driver {} maps no attribute value for {setting} = {value}",
                drivers.bios
            ));
        };
        for name in attribute_names(mapping.attribute, Some(&baseline.settings)) {
            if !baseline.settings.attributes.contains_key(&name) {
                return Err(format!(
                    "the UEFI settings baseline for hardware class '{hardware_class}' sets no \
                     attribute {name}, which {setting} changes, so release could not put it \
                     back; add {name} to that baseline"
                ));
            }
            if drivers.fixed.covers(&name) {
                return Err(format!(
                    "NICo's drivers own {name} on hardware class '{hardware_class}', so \
                     {setting} cannot change it"
                ));
            }
            attributes.insert(name, Value::from(attribute_value));
        }
    }
    Ok(attributes)
}

#[cfg(test)]
mod tests {
    use bmc_drivers::{CapabilitySelection, Driver};
    use bmc_platform::{
        BiosAttributePattern, BiosSettingMapping, BiosValue, CommonBiosSetting, FixedBiosSettings,
    };
    use chrono::Utc;
    use config_version::ConfigVersion;
    use model::uefi_settings::UefiSettingsDocument;
    use serde_json::json;

    use super::*;

    const CLASS: &str = "supermicro_sys-821ge-tnhr";

    const SNC: &[BiosSettingMapping] = &[BiosSettingMapping {
        setting: CommonBiosSetting::NumaZonesPerSocket,
        attribute: BiosAttributePattern::Prefix("SNC_"),
        values: &[
            (BiosValue::Integer(1), BiosValue::Text("Disable")),
            (
                BiosValue::Integer(2),
                BiosValue::Text("Enable SNC2 (2-clusters)"),
            ),
        ],
    }];

    fn drivers(fixed: FixedBiosSettings) -> ClassEndpoint {
        ClassEndpoint {
            address: "192.0.2.10".parse().unwrap(),
            bios: CapabilitySelection::Driver(Driver::SupermicroSmcBios),
            mappings: Some(SNC),
            fixed,
        }
    }

    fn baseline(attributes: Value) -> UefiSettingsBaseline {
        UefiSettingsBaseline {
            hardware_class: CLASS.to_string(),
            version: ConfigVersion::initial(),
            settings: UefiSettingsDocument {
                attributes: serde_json::from_value(attributes).unwrap(),
            },
            updated_at: Utc::now(),
            updated_by: "test".to_string(),
        }
    }

    #[test]
    fn a_prefix_mapping_writes_the_baseline_attribute_it_matches() {
        let zones = json!(2);
        let common = [(CommonBiosSetting::NumaZonesPerSocket, &zones)];
        let attributes = vendor_attributes(
            CLASS,
            &drivers(FixedBiosSettings::default()),
            &common,
            &baseline(json!({"SNC_F300": "Disable", "Power_CStates": 2})),
        )
        .unwrap();
        assert_eq!(
            attributes,
            BTreeMap::from([("SNC_F300".to_string(), json!("Enable SNC2 (2-clusters)"))])
        );
    }

    #[test]
    fn attributes_release_could_not_restore_or_the_drivers_own_are_refused() {
        let zones = json!(2);
        let common = [(CommonBiosSetting::NumaZonesPerSocket, &zones)];
        let uncovered = vendor_attributes(
            CLASS,
            &drivers(FixedBiosSettings::default()),
            &common,
            &baseline(json!({"Power_CStates": 2})),
        )
        .unwrap_err();
        assert_eq!(
            uncovered,
            "the UEFI settings baseline for hardware class 'supermicro_sys-821ge-tnhr' sets no \
             attribute SNC_*, which numa_zones_per_socket changes, so release could not put it \
             back; add SNC_* to that baseline"
        );
        let fixed = vendor_attributes(
            CLASS,
            &drivers(FixedBiosSettings::new([BiosAttributePattern::Exact(
                "SNC_F300",
            )])),
            &common,
            &baseline(json!({"SNC_F300": "Disable"})),
        )
        .unwrap_err();
        assert!(fixed.starts_with("NICo's drivers own SNC_F300"), "{fixed}");
        let unmapped_value = json!(4);
        let unmapped = vendor_attributes(
            CLASS,
            &drivers(FixedBiosSettings::default()),
            &[(CommonBiosSetting::NumaZonesPerSocket, &unmapped_value)],
            &baseline(json!({"SNC_F300": "Disable"})),
        )
        .unwrap_err();
        assert!(unmapped.contains("numa_zones_per_socket = 4"), "{unmapped}");
    }
}
