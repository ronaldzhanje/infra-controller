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
use std::collections::BTreeSet;

use ::rpc::forge as rpc;
use bmc_platform::{BiosAttributePattern, CommonBiosSetting, FixedBiosSettings};
use carbide_instrument::{Event, Instrumentation, LabelValue};
use config_version::ConfigVersion;
use model::uefi_settings::{
    CommonUefiSettings, DeleteUefiSettingsProfile, NewUefiSettingsProfile, UefiSettingsDocument,
    UefiSettingsProfile, UpdateUefiSettingsProfile, uncovered_profile_keys,
    validate_baseline_hardware_class,
};
use serde_json::Value;
use tonic::{Request, Response, Status};

use crate::CarbideError;
use crate::api::{Api, log_request_data};
use crate::auth::AuthContext;
use crate::handlers::uefi_settings_baseline::{
    ClassEndpoint, class_endpoints, require_drivers_backend, require_recorded_class,
};
use crate::handlers::utils::updated_by;

const KIND: &str = "UEFI settings profile";
const WHAT: &str = "UEFI settings profiles";

#[derive(Clone, Copy, Debug, Eq, LabelValue, PartialEq)]
enum UefiSettingsProfileOperation {
    Created,
    Updated,
    Deleted,
}

#[derive(Event)]
#[event(
    event_name = "uefi_settings_profile_changed",
    metric_name = "carbide_uefi_settings_profile_changes_total",
    component = "nico-api",
    log = info,
    metric = counter,
    message = "UEFI settings profile changed",
    describe = "Number of accepted UEFI settings profile create, update, and delete operations, by operation."
)]
struct UefiSettingsProfileChanged {
    #[label]
    operation: UefiSettingsProfileOperation,
    #[context]
    name: String,
    #[context]
    from_version: Option<String>,
    #[context]
    to_version: Option<String>,
    #[context]
    updated_by: String,
    #[context]
    hardware_classes: Option<String>,
    #[context]
    settings: Option<String>,
}

fn emit_change(
    instrumentation: &Instrumentation,
    operation: UefiSettingsProfileOperation,
    name: &str,
    from_version: Option<ConfigVersion>,
    updated_by: &str,
    profile: Option<&UefiSettingsProfile>,
) {
    instrumentation.emit(UefiSettingsProfileChanged {
        operation,
        name: name.to_string(),
        from_version: from_version.map(|version| version.to_string()),
        to_version: profile.map(|profile| profile.version.to_string()),
        updated_by: updated_by.to_string(),
        hardware_classes: profile.map(|profile| profile.hardware_classes.join(",")),
        settings: profile.and_then(|profile| serde_json::to_string(&profile.settings).ok()),
    })
}

pub(crate) async fn create(
    api: &Api,
    request: Request<rpc::CreateUefiSettingsProfileRequest>,
) -> Result<Response<rpc::UefiSettingsProfile>, Status> {
    log_request_data(&request);
    require_drivers_backend(api, WHAT)?;

    let updated_by = updated_by(request.extensions().get::<AuthContext>());
    let new_profile = NewUefiSettingsProfile::try_from(request.into_inner())?;

    let mut txn = api.txn_begin().await?;
    check_profile(
        api,
        &mut txn,
        &new_profile.hardware_classes,
        &new_profile.settings,
    )
    .await?;
    let profile = db::uefi_settings_profile::create(
        &mut txn,
        &new_profile.name,
        &new_profile.hardware_classes,
        &new_profile.settings,
        &updated_by,
    )
    .await
    .map_err(|error| match error {
        db::DatabaseError::AlreadyFoundError { kind, id } => {
            CarbideError::AlreadyFoundError { kind, id }
        }
        error => CarbideError::from(error),
    })?;
    txn.commit().await?;

    emit_change(
        &api.instrumentation,
        UefiSettingsProfileOperation::Created,
        &profile.name,
        None,
        &profile.updated_by,
        Some(&profile),
    );

    Ok(Response::new(profile.into()))
}

pub(crate) async fn update(
    api: &Api,
    request: Request<rpc::UpdateUefiSettingsProfileRequest>,
) -> Result<Response<rpc::UefiSettingsProfile>, Status> {
    log_request_data(&request);
    require_drivers_backend(api, WHAT)?;

    let updated_by = updated_by(request.extensions().get::<AuthContext>());
    let update = UpdateUefiSettingsProfile::try_from(request.into_inner())?;

    let mut txn = api.txn_begin().await?;
    let current = find_for_update(&mut txn, &update.name).await?;
    check_profile(api, &mut txn, &update.hardware_classes, &update.settings).await?;
    let expected_version = update.if_version_match.unwrap_or(current.version);

    let profile = db::uefi_settings_profile::update(
        &mut txn,
        &update.name,
        &update.hardware_classes,
        &update.settings,
        &updated_by,
        expected_version,
    )
    .await?;
    txn.commit().await?;

    emit_change(
        &api.instrumentation,
        UefiSettingsProfileOperation::Updated,
        &profile.name,
        Some(current.version),
        &profile.updated_by,
        Some(&profile),
    );

    Ok(Response::new(profile.into()))
}

pub(crate) async fn delete(
    api: &Api,
    request: Request<rpc::DeleteUefiSettingsProfileRequest>,
) -> Result<Response<rpc::DeleteUefiSettingsProfileResponse>, Status> {
    log_request_data(&request);
    require_drivers_backend(api, WHAT)?;

    let updated_by = updated_by(request.extensions().get::<AuthContext>());
    let delete = DeleteUefiSettingsProfile::try_from(request.into_inner())?;

    let mut txn = api.txn_begin().await?;
    let current = find_for_update(&mut txn, &delete.name).await?;
    let expected_version = delete.if_version_match.unwrap_or(current.version);
    db::uefi_settings_profile::delete(&mut txn, &delete.name, expected_version).await?;
    txn.commit().await?;

    emit_change(
        &api.instrumentation,
        UefiSettingsProfileOperation::Deleted,
        &delete.name,
        Some(current.version),
        &updated_by,
        None,
    );

    Ok(Response::new(rpc::DeleteUefiSettingsProfileResponse {}))
}

pub(crate) async fn get(
    api: &Api,
    request: Request<rpc::GetUefiSettingsProfileRequest>,
) -> Result<Response<rpc::UefiSettingsProfile>, Status> {
    log_request_data(&request);

    let name = request.into_inner().name;
    let profile = db::uefi_settings_profile::find(&api.database_connection, &name)
        .await?
        .ok_or_else(|| not_found(&name))?;

    Ok(Response::new(profile.into()))
}

pub(crate) async fn list(
    api: &Api,
    request: Request<rpc::ListUefiSettingsProfilesRequest>,
) -> Result<Response<rpc::ListUefiSettingsProfilesResponse>, Status> {
    log_request_data(&request);

    let hardware_class = request.into_inner().hardware_class;
    if let Some(hardware_class) = &hardware_class {
        validate_baseline_hardware_class(hardware_class)
            .map_err(|error| CarbideError::InvalidArgument(error.to_string()))?;
    }
    let profiles =
        db::uefi_settings_profile::list(&api.database_connection, hardware_class.as_deref())
            .await?;

    Ok(Response::new(rpc::ListUefiSettingsProfilesResponse {
        profiles: profiles.into_iter().map(Into::into).collect(),
    }))
}

/// One common setting and the attribute a hardware class's BIOS driver
/// writes for it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct MappedAttribute {
    pub(crate) setting: CommonBiosSetting,
    pub(crate) attribute: BiosAttributePattern,
}

/// Refuses a profile NICo could not write, or release could not undo, on
/// every hardware class it lists.
async fn check_profile(
    api: &Api,
    txn: &mut sqlx::PgConnection,
    hardware_classes: &[String],
    settings: &CommonUefiSettings,
) -> Result<(), CarbideError> {
    let common = common_settings(settings)?;
    for hardware_class in hardware_classes {
        require_recorded_class(txn, hardware_class).await?;
        let endpoints = class_endpoints(api, txn, hardware_class).await?;
        let mapped = mapped_attributes(hardware_class, &common, &endpoints)?;
        let baseline = db::uefi_settings_baseline::find_for_update(txn, hardware_class).await?;
        let baseline = baseline.as_ref().map(|baseline| &baseline.settings);
        refuse_fixed_attributes(hardware_class, &mapped, &class_fixed(&endpoints), baseline)?;
        refuse_uncovered_attributes(hardware_class, &mapped, baseline)?;
    }
    Ok(())
}

fn class_fixed(endpoints: &[ClassEndpoint]) -> FixedBiosSettings {
    let mut fixed = FixedBiosSettings::default();
    for endpoint in endpoints {
        fixed.extend(endpoint.fixed.clone());
    }
    fixed
}

/// The profile's settings by common setting, refusing a name that is not a
/// common setting and a value of the wrong type.
pub(crate) fn common_settings(
    settings: &CommonUefiSettings,
) -> Result<Vec<(CommonBiosSetting, &Value)>, CarbideError> {
    settings
        .settings
        .iter()
        .map(|(name, value)| {
            let setting = CommonBiosSetting::from_name(name).ok_or_else(|| {
                let known: Vec<&str> = CommonBiosSetting::ALL
                    .into_iter()
                    .map(CommonBiosSetting::as_str)
                    .collect();
                CarbideError::InvalidArgument(format!(
                    "UEFI setting '{name}' is not a common setting; a profile names one of {}",
                    known.join(", ")
                ))
            })?;
            if !setting.takes(value) {
                return Err(CarbideError::InvalidArgument(format!(
                    "UEFI setting {setting} takes {}, not {value}",
                    setting.value_description()
                )));
            }
            Ok((setting, value))
        })
        .collect()
}

/// The attributes the BIOS drivers of `endpoints` write for `common`,
/// refusing a setting or value one of them does not map.
pub(crate) fn mapped_attributes(
    hardware_class: &str,
    common: &[(CommonBiosSetting, &Value)],
    endpoints: &[ClassEndpoint],
) -> Result<Vec<MappedAttribute>, CarbideError> {
    if endpoints.is_empty() {
        return Err(CarbideError::FailedPrecondition(format!(
            "no explored endpoint of hardware class '{hardware_class}' reports a service root, so \
             NICo cannot tell which BIOS driver writes its settings; explore its BMCs again"
        )));
    }
    let mut mapped = Vec::new();
    for endpoint in endpoints {
        let Some(mappings) = endpoint.mappings else {
            return Err(CarbideError::FailedPrecondition(format!(
                "hardware class '{hardware_class}' has no BIOS driver on BMC {}, so NICo cannot \
                 write UEFI settings there; remove '{hardware_class}' from the profile, or add a \
                 bmc_driver_rules entry that selects a BIOS driver for it",
                endpoint.address
            )));
        };
        for (setting, value) in common {
            let Some(mapping) = mappings.iter().find(|mapping| mapping.setting == *setting) else {
                return Err(CarbideError::InvalidArgument(format!(
                    "BIOS driver {} of hardware class '{hardware_class}' (BMC {}) maps no \
                     attribute for {setting}; remove {setting} or '{hardware_class}' from the \
                     profile, or add a {setting} mapping to that driver",
                    endpoint.bios, endpoint.address
                )));
            };
            if mapping.attribute_value(value).is_none() {
                let values: Vec<String> = mapping
                    .common_values()
                    .map(|value| value.to_string())
                    .collect();
                return Err(CarbideError::InvalidArgument(format!(
                    "BIOS driver {} of hardware class '{hardware_class}' maps {setting} to {} \
                     for {} only, not {value}; use one of those values, or add {value} to that \
                     driver's mapping",
                    endpoint.bios,
                    mapping.attribute,
                    values.join(", ")
                )));
            }
            let attribute = MappedAttribute {
                setting: *setting,
                attribute: mapping.attribute,
            };
            if !mapped.contains(&attribute) {
                mapped.push(attribute);
            }
        }
    }
    Ok(mapped)
}

/// Every attribute the BIOS drivers of `endpoints` map for the profile's
/// settings, skipping names and values they do not map.
pub(crate) fn profile_attributes(
    settings: &CommonUefiSettings,
    endpoints: &[ClassEndpoint],
) -> Vec<MappedAttribute> {
    let mut mapped = Vec::new();
    for setting in settings
        .settings
        .keys()
        .filter_map(|name| CommonBiosSetting::from_name(name))
    {
        for mappings in endpoints.iter().filter_map(|endpoint| endpoint.mappings) {
            for mapping in mappings.iter().filter(|mapping| mapping.setting == setting) {
                let attribute = MappedAttribute {
                    setting,
                    attribute: mapping.attribute,
                };
                if !mapped.contains(&attribute) {
                    mapped.push(attribute);
                }
            }
        }
    }
    mapped
}

/// The names of the attributes `mapped` writes: an exact name as it is, and a
/// pattern as the `baseline` attributes it matches, or as the pattern itself
/// when none does.
pub(crate) fn profile_attribute_keys(
    mapped: &[MappedAttribute],
    baseline: &UefiSettingsDocument,
) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for attribute in mapped {
        keys.extend(attribute_names(attribute.attribute, Some(baseline)));
    }
    keys
}

pub(crate) fn attribute_names(
    attribute: BiosAttributePattern,
    baseline: Option<&UefiSettingsDocument>,
) -> Vec<String> {
    if let BiosAttributePattern::Exact(name) = attribute {
        return vec![name.to_string()];
    }
    let matched: Vec<String> = baseline
        .into_iter()
        .flat_map(|baseline| baseline.attributes.keys())
        .filter(|name| attribute.matches(name))
        .cloned()
        .collect();
    if matched.is_empty() {
        vec![attribute.to_string()]
    } else {
        matched
    }
}

fn refuse_fixed_attributes(
    hardware_class: &str,
    mapped: &[MappedAttribute],
    fixed: &FixedBiosSettings,
    baseline: Option<&UefiSettingsDocument>,
) -> Result<(), CarbideError> {
    for attribute in mapped {
        for name in attribute_names(attribute.attribute, baseline) {
            if fixed.covers(&name) {
                return Err(CarbideError::InvalidArgument(format!(
                    "NICo's drivers own {name} on hardware class '{hardware_class}', so {} \
                     cannot change it; remove {} from the profile, or fix the driver mapping \
                     that writes {name}",
                    attribute.setting, attribute.setting
                )));
            }
        }
    }
    Ok(())
}

fn refuse_uncovered_attributes(
    hardware_class: &str,
    mapped: &[MappedAttribute],
    baseline: Option<&UefiSettingsDocument>,
) -> Result<(), CarbideError> {
    let Some(baseline) = baseline else {
        let names: Vec<String> = mapped
            .iter()
            .flat_map(|attribute| attribute_names(attribute.attribute, None))
            .collect();
        let names = names.join(", ");
        return Err(CarbideError::FailedPrecondition(format!(
            "hardware class '{hardware_class}' has no UEFI settings baseline, so release could \
             not put back {names}; create a baseline for '{hardware_class}' that sets {names} \
             first"
        )));
    };
    for attribute in mapped {
        let keys: BTreeSet<String> = attribute_names(attribute.attribute, Some(baseline))
            .into_iter()
            .collect();
        let uncovered = uncovered_profile_keys(baseline, std::slice::from_ref(&keys), &[]);
        if !uncovered.is_empty() {
            let uncovered = uncovered.into_iter().collect::<Vec<_>>().join(", ");
            return Err(CarbideError::FailedPrecondition(format!(
                "the UEFI settings baseline for hardware class '{hardware_class}' does not set \
                 {uncovered}, which {} changes, so release could not put it back; add \
                 {uncovered} to that baseline first",
                attribute.setting
            )));
        }
    }
    Ok(())
}

/// Refuses a baseline for `hardware_class` holding `settings` when it drops
/// an attribute that a profile supporting that class, or a profile version an
/// instance of that class holds, changes.
pub(crate) async fn refuse_dropping_profile_attributes(
    api: &Api,
    txn: &mut sqlx::PgConnection,
    hardware_class: &str,
    settings: &UefiSettingsDocument,
) -> Result<(), CarbideError> {
    refuse_dropping_held_attributes(txn, hardware_class, settings).await?;
    let profiles = db::uefi_settings_profile::list(&mut *txn, Some(hardware_class)).await?;
    if profiles.is_empty() {
        return Ok(());
    }
    let endpoints = class_endpoints(api, txn, hardware_class).await?;
    for profile in profiles {
        let keys =
            profile_attribute_keys(&profile_attributes(&profile.settings, &endpoints), settings);
        let uncovered = uncovered_profile_keys(settings, std::slice::from_ref(&keys), &[]);
        if !uncovered.is_empty() {
            let uncovered = uncovered.into_iter().collect::<Vec<_>>().join(", ");
            return Err(CarbideError::FailedPrecondition(format!(
                "UEFI settings profile '{}' changes {uncovered} on hardware class \
                 '{hardware_class}', and release restores the baseline's value; keep {uncovered} \
                 in the baseline, or remove '{hardware_class}' from that profile first",
                profile.name
            )));
        }
    }
    Ok(())
}

async fn refuse_dropping_held_attributes(
    txn: &mut sqlx::PgConnection,
    hardware_class: &str,
    settings: &UefiSettingsDocument,
) -> Result<(), CarbideError> {
    for held in
        db::instance::uefi_settings::held_for_hardware_class(&mut *txn, hardware_class).await?
    {
        let keys = held.settings.profile_keys();
        let uncovered = uncovered_profile_keys(settings, &[], std::slice::from_ref(&keys));
        if !uncovered.is_empty() {
            let uncovered = uncovered.into_iter().collect::<Vec<_>>().join(", ");
            return Err(CarbideError::FailedPrecondition(format!(
                "instance {} holds UEFI settings profile '{}' version {}, which changes \
                 {uncovered} on hardware class '{hardware_class}', and its release restores the \
                 baseline's value; keep {uncovered} in the baseline until that instance is \
                 released",
                held.instance_id, held.settings.profile, held.settings.profile_version
            )));
        }
    }
    Ok(())
}

/// Refuses deleting the baseline of `hardware_class` while a profile supports
/// that class.
pub(crate) async fn refuse_baseline_delete_under_profiles(
    txn: &mut sqlx::PgConnection,
    hardware_class: &str,
) -> Result<(), CarbideError> {
    let profiles = db::uefi_settings_profile::list(&mut *txn, Some(hardware_class)).await?;
    if profiles.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = profiles.into_iter().map(|profile| profile.name).collect();
    Err(CarbideError::FailedPrecondition(format!(
        "UEFI settings profiles {} support hardware class '{hardware_class}', and release puts \
         their settings back from this baseline; remove '{hardware_class}' from those profiles \
         first",
        names.join(", ")
    )))
}

async fn find_for_update(
    txn: &mut sqlx::PgConnection,
    name: &str,
) -> Result<UefiSettingsProfile, CarbideError> {
    db::uefi_settings_profile::find_for_update(txn, name)
        .await?
        .ok_or_else(|| not_found(name))
}

fn not_found(name: &str) -> CarbideError {
    CarbideError::NotFoundError {
        kind: KIND,
        id: name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use bmc_drivers::{CapabilitySelection, Driver};
    use bmc_platform::{BiosSettingMapping, BiosValue};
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

    const EGM: &[BiosSettingMapping] = &[BiosSettingMapping {
        setting: CommonBiosSetting::GraceEgm,
        attribute: BiosAttributePattern::Exact("EGM"),
        values: &[
            (BiosValue::Bool(false), BiosValue::Bool(false)),
            (BiosValue::Bool(true), BiosValue::Bool(true)),
        ],
    }];

    fn endpoint(
        address: &str,
        driver: Driver,
        mappings: Option<&'static [BiosSettingMapping]>,
    ) -> ClassEndpoint {
        ClassEndpoint {
            address: address.parse().unwrap(),
            bios: CapabilitySelection::Driver(driver),
            mappings,
            fixed: FixedBiosSettings::default(),
        }
    }

    fn smc() -> ClassEndpoint {
        endpoint("192.0.2.1", Driver::SupermicroSmcBios, Some(SNC))
    }

    fn profile(settings: Value) -> CommonUefiSettings {
        CommonUefiSettings {
            settings: serde_json::from_value(settings).unwrap(),
        }
    }

    fn baseline(attributes: Value) -> UefiSettingsDocument {
        UefiSettingsDocument {
            attributes: serde_json::from_value(attributes).unwrap(),
        }
    }

    fn message(error: CarbideError) -> String {
        match error {
            CarbideError::InvalidArgument(message) | CarbideError::FailedPrecondition(message) => {
                message
            }
            other => panic!("unexpected error {other:?}"),
        }
    }

    fn snc() -> MappedAttribute {
        MappedAttribute {
            setting: CommonBiosSetting::NumaZonesPerSocket,
            attribute: BiosAttributePattern::Prefix("SNC_"),
        }
    }

    #[test]
    fn a_profile_names_common_settings_with_values_of_their_type() {
        let settings = profile(json!({"numa_zones_per_socket": 2, "grace_egm": true}));
        assert_eq!(
            common_settings(&settings).unwrap(),
            [
                (CommonBiosSetting::GraceEgm, &json!(true)),
                (CommonBiosSetting::NumaZonesPerSocket, &json!(2)),
            ]
        );
        for (settings, expected) in [
            (
                json!({"SNC_F300": "Auto"}),
                "UEFI setting 'SNC_F300' is not a common setting; a profile names one of \
                 numa_zones_per_socket, grace_egm",
            ),
            (
                json!({"numa_zones_per_socket": 0}),
                "UEFI setting numa_zones_per_socket takes a whole number of NUMA zones per \
                 socket, not 0",
            ),
            (
                json!({"grace_egm": "on"}),
                "UEFI setting grace_egm takes true or false, not \"on\"",
            ),
        ] {
            let error = common_settings(&profile(settings)).unwrap_err();
            assert_eq!(message(error), expected);
        }
    }

    #[test]
    fn every_endpoint_of_the_class_maps_each_setting_and_value() {
        let two = json!(2);
        let four = json!(4);
        let egm = json!(true);
        assert_eq!(
            mapped_attributes(
                CLASS,
                &[(CommonBiosSetting::NumaZonesPerSocket, &two)],
                &[
                    smc(),
                    endpoint("192.0.2.2", Driver::SupermicroSmcBios, Some(SNC))
                ],
            )
            .unwrap(),
            [snc()]
        );
        for (common, endpoints, expected) in [
            (
                (CommonBiosSetting::NumaZonesPerSocket, &four),
                vec![smc()],
                "BIOS driver supermicro-smc-bios of hardware class 'supermicro_sys-821ge-tnhr' \
                 maps numa_zones_per_socket to SNC_* for 1, 2 only, not 4; use one of those \
                 values, or add 4 to that driver's mapping",
            ),
            (
                (CommonBiosSetting::GraceEgm, &egm),
                vec![
                    endpoint("192.0.2.3", Driver::NvidiaGbx00Bios, Some(EGM)),
                    smc(),
                ],
                "BIOS driver supermicro-smc-bios of hardware class 'supermicro_sys-821ge-tnhr' \
                 (BMC 192.0.2.1) maps no attribute for grace_egm; remove grace_egm or \
                 'supermicro_sys-821ge-tnhr' from the profile, or add a grace_egm mapping to \
                 that driver",
            ),
            (
                (CommonBiosSetting::NumaZonesPerSocket, &two),
                vec![smc(), endpoint("192.0.2.4", Driver::AmiMegaRacBios, None)],
                "hardware class 'supermicro_sys-821ge-tnhr' has no BIOS driver on BMC \
                 192.0.2.4, so NICo cannot write UEFI settings there; remove \
                 'supermicro_sys-821ge-tnhr' from the profile, or add a bmc_driver_rules entry \
                 that selects a BIOS driver for it",
            ),
            (
                (CommonBiosSetting::NumaZonesPerSocket, &two),
                vec![],
                "no explored endpoint of hardware class 'supermicro_sys-821ge-tnhr' reports a \
                 service root, so NICo cannot tell which BIOS driver writes its settings; \
                 explore its BMCs again",
            ),
        ] {
            let error = mapped_attributes(CLASS, &[common], &endpoints).unwrap_err();
            assert_eq!(message(error), expected);
        }
    }

    #[test]
    fn a_mapped_attribute_a_driver_fixes_is_refused() {
        let fixed = FixedBiosSettings::new([BiosAttributePattern::Contains("SNC")]);
        let with_snc = baseline(json!({"SNC_F300": "Auto", "NUMA_003B": "Enabled"}));
        let error = refuse_fixed_attributes(CLASS, &[snc()], &fixed, Some(&with_snc)).unwrap_err();
        assert!(matches!(error, CarbideError::InvalidArgument(_)));
        assert_eq!(
            message(error),
            "NICo's drivers own SNC_F300 on hardware class 'supermicro_sys-821ge-tnhr', so \
             numa_zones_per_socket cannot change it; remove numa_zones_per_socket from the \
             profile, or fix the driver mapping that writes SNC_F300"
        );

        let egm = MappedAttribute {
            setting: CommonBiosSetting::GraceEgm,
            attribute: BiosAttributePattern::Exact("EGM"),
        };
        let fixed_egm = FixedBiosSettings::new([BiosAttributePattern::Exact("EGM")]);
        assert!(refuse_fixed_attributes(CLASS, &[egm], &fixed_egm, None).is_err());
        assert!(
            refuse_fixed_attributes(CLASS, &[snc(), egm], &FixedBiosSettings::default(), None)
                .is_ok()
        );
    }

    #[test]
    fn the_baseline_sets_every_mapped_attribute() {
        let error = refuse_uncovered_attributes(CLASS, &[snc()], None).unwrap_err();
        assert!(matches!(error, CarbideError::FailedPrecondition(_)));
        assert_eq!(
            message(error),
            "hardware class 'supermicro_sys-821ge-tnhr' has no UEFI settings baseline, so \
             release could not put back SNC_*; create a baseline for \
             'supermicro_sys-821ge-tnhr' that sets SNC_* first"
        );

        let without = baseline(json!({"NUMA_003B": "Enabled"}));
        let error = refuse_uncovered_attributes(CLASS, &[snc()], Some(&without)).unwrap_err();
        assert_eq!(
            message(error),
            "the UEFI settings baseline for hardware class 'supermicro_sys-821ge-tnhr' does not \
             set SNC_*, which numa_zones_per_socket changes, so release could not put it back; \
             add SNC_* to that baseline first"
        );

        let with = baseline(json!({"SNC_F300": "Auto"}));
        refuse_uncovered_attributes(CLASS, &[snc()], Some(&with)).unwrap();
    }

    #[test]
    fn pattern_attributes_resolve_to_the_baseline_names_they_match() {
        let egm = MappedAttribute {
            setting: CommonBiosSetting::GraceEgm,
            attribute: BiosAttributePattern::Exact("EGM"),
        };
        let with = baseline(json!({"SNC_F300": "Auto", "NUMA_003B": "Enabled"}));
        assert_eq!(
            profile_attribute_keys(&[snc(), egm], &with),
            BTreeSet::from(["EGM".to_string(), "SNC_F300".to_string()])
        );
        assert_eq!(
            profile_attribute_keys(&[snc()], &baseline(json!({"NUMA_003B": "Enabled"}))),
            BTreeSet::from(["SNC_*".to_string()])
        );
    }

    #[test]
    fn profile_attributes_skip_what_the_drivers_do_not_map() {
        let settings = profile(json!({
            "numa_zones_per_socket": 8,
            "grace_egm": true,
            "retired_setting": 1,
        }));
        assert_eq!(
            profile_attributes(
                &settings,
                &[smc(), endpoint("192.0.2.4", Driver::AmiMegaRacBios, None)]
            ),
            [snc()]
        );
        assert!(profile_attributes(&settings, &[]).is_empty());
    }
}
