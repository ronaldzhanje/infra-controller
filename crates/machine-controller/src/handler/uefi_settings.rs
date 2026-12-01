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

use bmc_backend::BackendBmc;
use bmc_platform::{BiosDiff, BiosSettings, PlatformError};
use carbide_redfish::state_handler::state_handler_platform_error as platform_error;
use carbide_uuid::instance::InstanceId;
use config_version::ConfigVersion;
use futures_util::FutureExt;
use health_report::{HealthProbeAlert, HealthReport};
use model::instance::snapshot::InstanceSnapshot;
use model::instance::uefi_settings::{InstanceUefiSettingsPhase, UefiSettingDrift};
use model::machine::ManagedHostStateSnapshot;
use serde_json::Value;
use state_controller::db_write_batch::WriteOpFn;
use state_controller::state_handler::{StateHandlerContext, StateHandlerError};

use crate::context::{MachineStateHandlerContextObjects, MachineStateHandlerServices};
use crate::platform_config::{self, Baseline, HeldSettingsCheck};

const MAX_LISTED_SETTINGS: usize = 20;

/// The UEFI settings profile version an instance holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct HeldProfile {
    pub(super) name: String,
    pub(super) version: ConfigVersion,
}

#[derive(Clone, Debug)]
pub(super) struct HostBaseline {
    pub(super) hardware_class: String,
    pub(super) version: ConfigVersion,
    pub(super) baseline: Baseline,
    /// The profile the host's live instance holds; the settings are then the
    /// instance's copy, not the current baseline.
    pub(super) profile: Option<HeldProfile>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct BaselineDrift {
    pub(super) hardware_class: String,
    pub(super) version: ConfigVersion,
    pub(super) profile: Option<HeldProfile>,
    pub(super) mismatched: Vec<BiosDiff>,
    pub(super) unreported: Vec<BiosDiff>,
    pub(super) unwritten: Option<String>,
    /// Whether NICo may write the settings to fix the drift.
    pub(super) fixable: bool,
}

impl BaselineDrift {
    pub(super) fn needs_write(&self) -> bool {
        self.fixable && !self.mismatched.is_empty()
    }

    fn setting_drift(&self) -> Vec<UefiSettingDrift> {
        self.mismatched
            .iter()
            .chain(&self.unreported)
            .map(|difference| UefiSettingDrift {
                attribute: difference.key.clone(),
                expected: difference.expected.clone(),
                actual: difference.actual.clone(),
            })
            .collect()
    }

    fn message(&self) -> String {
        let mut parts: Vec<String> = self
            .unwritten
            .iter()
            .map(|reason| format!("not written: {reason}"))
            .collect();
        parts.extend(
            self.mismatched
                .iter()
                .take(MAX_LISTED_SETTINGS)
                .map(|difference| {
                    format!(
                        "{} expected {}, BMC reports {}",
                        difference.key,
                        difference.expected,
                        difference
                            .actual
                            .as_ref()
                            .map_or_else(|| "nothing".to_string(), Value::to_string)
                    )
                }),
        );
        if self.mismatched.len() > MAX_LISTED_SETTINGS {
            parts.push(format!(
                "{} more",
                self.mismatched.len() - MAX_LISTED_SETTINGS
            ));
        }
        if !self.unreported.is_empty() {
            let unreported: Vec<&str> = self
                .unreported
                .iter()
                .map(|difference| difference.key.as_str())
                .collect();
            parts.push(format!("BMC does not report {}", unreported.join(", ")));
        }
        match &self.profile {
            Some(profile) => format!(
                "UEFI settings profile {} {} with baseline {} for {}: {}",
                profile.name,
                profile.version,
                self.version,
                self.hardware_class,
                parts.join("; ")
            ),
            None => format!(
                "UEFI settings baseline {} for {}: {}",
                self.version,
                self.hardware_class,
                parts.join("; ")
            ),
        }
    }
}

pub(super) fn machine_is_free(mh_snapshot: &ManagedHostStateSnapshot) -> bool {
    mh_snapshot
        .instance
        .as_ref()
        .is_none_or(|instance| instance.deleted.is_some())
}

fn holding_instance(mh_snapshot: &ManagedHostStateSnapshot) -> Option<&InstanceSnapshot> {
    mh_snapshot
        .instance
        .as_ref()
        .filter(|instance| instance.deleted.is_none() && instance.uefi_settings.is_some())
}

fn held_baseline(instance: &InstanceSnapshot) -> Option<HostBaseline> {
    let held = instance.uefi_settings.as_ref()?;
    let applying = instance.uefi_settings_status.phase == InstanceUefiSettingsPhase::Applying;
    Some(HostBaseline {
        hardware_class: held.hardware_class.clone(),
        version: held.baseline_version,
        baseline: Baseline {
            settings: BiosSettings {
                attributes: held.expected(),
            },
            write: applying,
            enforced: if applying {
                held.profile_keys()
            } else {
                BTreeSet::new()
            },
        },
        profile: Some(HeldProfile {
            name: held.profile.clone(),
            version: held.profile_version,
        }),
    })
}

pub(super) async fn load_baseline(
    services: &MachineStateHandlerServices,
    bmc: &BackendBmc,
    mh_snapshot: &ManagedHostStateSnapshot,
) -> Result<Option<HostBaseline>, StateHandlerError> {
    if matches!(bmc, BackendBmc::Libredfish(_)) {
        return Ok(None);
    }
    if let Some(instance) = holding_instance(mh_snapshot) {
        return Ok(held_baseline(instance));
    }
    let Some(address) = mh_snapshot.host_snapshot.status.bmc_info.ip else {
        return Ok(None);
    };
    let Some(stored) =
        db::uefi_settings_baseline::find_for_bmc_ip(&services.db_pool, address).await?
    else {
        return Ok(None);
    };
    Ok(Some(HostBaseline {
        hardware_class: stored.hardware_class,
        version: stored.version,
        baseline: Baseline {
            settings: BiosSettings {
                attributes: stored.settings.attributes,
            },
            write: machine_is_free(mh_snapshot),
            enforced: BTreeSet::new(),
        },
        profile: None,
    }))
}

pub(super) fn baseline_drift(
    baseline: Option<&HostBaseline>,
    differences: &[BiosDiff],
    unresolved_drivers: Option<&str>,
) -> Option<BaselineDrift> {
    let baseline =
        baseline.filter(|baseline| baseline.baseline.write || baseline.profile.is_some())?;
    let mut mismatched = Vec::new();
    let mut unreported = Vec::new();
    for difference in differences {
        match &difference.actual {
            None => unreported.push(difference.clone()),
            Some(actual) if !bios_value_matches(actual, &difference.expected) => {
                mismatched.push(difference.clone())
            }
            Some(_) => {}
        }
    }
    let unwritten = unresolved_drivers.map(str::to_string);
    (!mismatched.is_empty() || !unreported.is_empty() || unwritten.is_some()).then(|| {
        BaselineDrift {
            hardware_class: baseline.hardware_class.clone(),
            version: baseline.version,
            profile: baseline.profile.clone(),
            mismatched,
            unreported,
            unwritten,
            fixable: baseline.baseline.write,
        }
    })
}

pub(super) fn bios_value_matches(have: &Value, want: &Value) -> bool {
    match (have, want) {
        (Value::Number(have), Value::Number(want)) => have.as_f64() == want.as_f64(),
        (Value::String(text), Value::Number(number))
        | (Value::Number(number), Value::String(text)) => {
            text.trim().parse::<f64>().ok() == number.as_f64()
        }
        (Value::String(text), Value::Bool(flag)) | (Value::Bool(flag), Value::String(text)) => text
            .trim()
            .eq_ignore_ascii_case(if *flag { "true" } else { "false" }),
        _ => have == want,
    }
}

pub(super) fn drift_report(drift: Option<&BaselineDrift>) -> HealthReport {
    let mut report = HealthReport::empty(HealthReport::UEFI_SETTINGS_SOURCE.to_string());
    report.observed_at = Some(chrono::Utc::now());
    report.alerts = drift
        .map(|drift| {
            HealthProbeAlert::uefi_settings_not_applied(
                drift.hardware_class.clone(),
                drift.message(),
            )
        })
        .into_iter()
        .collect();
    report
}

pub(super) fn record_drift(
    ctx: &mut StateHandlerContext<'_, MachineStateHandlerContextObjects>,
    mh_snapshot: &ManagedHostStateSnapshot,
    drift: Option<&BaselineDrift>,
) {
    let stored = mh_snapshot
        .host_snapshot
        .health_reports
        .merges
        .contains_key(HealthReport::UEFI_SETTINGS_SOURCE);
    if drift.is_none() && !stored {
        return;
    }
    if let Some(drift) = drift {
        tracing::warn!(
            machine_id = %mh_snapshot.host_snapshot.id,
            hardware_class = %drift.hardware_class,
            baseline_version = %drift.version,
            mismatched = drift.mismatched.len(),
            unreported = ?drift.unreported,
            unwritten = ?drift.unwritten,
            "UEFI settings differ from the baseline"
        );
    }
    let machine_id = mh_snapshot.host_snapshot.id.into();
    let report = drift_report(drift);
    let write: WriteOpFn = Box::new(move |txn| {
        async move {
            db::machine::update_uefi_settings_health_report(txn, &machine_id, &report).await?;
            Ok(())
        }
        .boxed()
    });
    ctx.pending_db_writes.push(write);
}

/// Records on the host's live instance the settings that differ from the
/// copy it holds, when `drift` compared the host with that copy.
pub(super) fn record_instance_drift(
    ctx: &mut StateHandlerContext<'_, MachineStateHandlerContextObjects>,
    mh_snapshot: &ManagedHostStateSnapshot,
    drift: Option<&BaselineDrift>,
) {
    let Some(instance) = holding_instance(mh_snapshot) else {
        return;
    };
    let drift = drift
        .filter(|drift| drift.profile.is_some())
        .map(BaselineDrift::setting_drift)
        .unwrap_or_default();
    if drift == instance.uefi_settings_status.drift {
        return;
    }
    let instance_id = instance.id;
    let write: WriteOpFn = Box::new(move |txn| {
        async move {
            db::instance::uefi_settings::record_drift(txn, instance_id, &drift).await?;
            Ok(())
        }
        .boxed()
    });
    ctx.pending_db_writes.push(write);
}

/// Records how far NICo got writing the profile the host's instance holds.
pub(super) fn record_phase(
    ctx: &mut StateHandlerContext<'_, MachineStateHandlerContextObjects>,
    instance_id: InstanceId,
    phase: InstanceUefiSettingsPhase,
    failure: Option<String>,
) {
    let write: WriteOpFn = Box::new(move |txn| {
        async move {
            db::instance::uefi_settings::set_phase(txn, instance_id, phase, failure.as_deref())
                .await?;
            Ok(())
        }
        .boxed()
    });
    ctx.pending_db_writes.push(write);
}

/// The instance whose profile NICo is writing on this host, if any.
pub(super) fn applying_instance(mh_snapshot: &ManagedHostStateSnapshot) -> Option<InstanceId> {
    mh_snapshot
        .instance
        .as_ref()
        .filter(|instance| {
            instance.uefi_settings.is_some()
                && instance.uefi_settings_status.phase == InstanceUefiSettingsPhase::Applying
        })
        .map(|instance| instance.id)
}

/// Whether NICo failed to write the profile the host's instance holds.
pub(super) fn profile_failed(mh_snapshot: &ManagedHostStateSnapshot) -> bool {
    mh_snapshot.instance.as_ref().is_some_and(|instance| {
        instance.uefi_settings.is_some()
            && instance.uefi_settings_status.phase == InstanceUefiSettingsPhase::Failed
    })
}

/// What the reboot before handover does about the instance's profile.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum BeforeHandover {
    /// Nothing to write: no profile, written already, or the host has it.
    Reboot,
    /// Write the profile first, during NICo's own reboots.
    Apply,
    /// NICo cannot write the profile, and the instance fails for this reason.
    Fail(String),
}

/// Decides, before the reboot that hands the host to the tenant, whether the
/// profile the instance holds must be written first, and records the phase.
pub(super) async fn before_handover(
    ctx: &mut StateHandlerContext<'_, MachineStateHandlerContextObjects>,
    mh_snapshot: &ManagedHostStateSnapshot,
) -> Result<BeforeHandover, StateHandlerError> {
    let Some(instance) = holding_instance(mh_snapshot) else {
        return Ok(BeforeHandover::Reboot);
    };
    if matches!(
        instance.uefi_settings_status.phase,
        InstanceUefiSettingsPhase::Applied | InstanceUefiSettingsPhase::Failed
    ) {
        return Ok(BeforeHandover::Reboot);
    }
    let Some(held) = instance.uefi_settings.as_ref() else {
        return Ok(BeforeHandover::Reboot);
    };
    let bmc = ctx.services.connect_bmc(&mh_snapshot.host_snapshot).await?;
    let check = platform_config::held_settings_differences(
        &bmc,
        &BiosSettings {
            attributes: held.expected(),
        },
    )
    .await
    .map_err(|error| platform_error("uefi_settings_status", error))?;
    let decision = decide_before_handover(
        &mh_snapshot.host_snapshot.id.to_string(),
        &held.profile,
        held.profile_version,
        &held.profile_keys(),
        check,
    );
    let phase = match &decision {
        BeforeHandover::Reboot => InstanceUefiSettingsPhase::Applied,
        BeforeHandover::Apply => InstanceUefiSettingsPhase::Applying,
        BeforeHandover::Fail(_) => InstanceUefiSettingsPhase::Failed,
    };
    let failure = match &decision {
        BeforeHandover::Fail(reason) => Some(reason.clone()),
        _ => None,
    };
    tracing::info!(
        machine_id = %mh_snapshot.host_snapshot.id,
        instance_id = %instance.id,
        profile = %held.profile,
        profile_version = %held.profile_version,
        ?decision,
        "checked the UEFI settings profile before handover"
    );
    record_phase(ctx, instance.id, phase, failure);
    Ok(decision)
}

fn decide_before_handover(
    machine_id: &str,
    profile: &str,
    profile_version: ConfigVersion,
    profile_keys: &BTreeSet<String>,
    check: HeldSettingsCheck,
) -> BeforeHandover {
    let differences = match check {
        HeldSettingsCheck::Unwritable(reason) => {
            return BeforeHandover::Fail(format!(
                "UEFI settings profile {profile} {profile_version} cannot be written on machine \
                 {machine_id}: {reason}"
            ));
        }
        HeldSettingsCheck::Differences(differences) => differences,
    };
    let unreported: Vec<&str> = differences
        .iter()
        .filter(|difference| difference.actual.is_none() && profile_keys.contains(&difference.key))
        .map(|difference| difference.key.as_str())
        .collect();
    if !unreported.is_empty() {
        return BeforeHandover::Fail(format!(
            "UEFI settings profile {profile} {profile_version} sets {}, which the BIOS of machine \
             {machine_id} does not report; release the instance and pick a profile its hardware \
             supports, or fix the driver mapping",
            unreported.join(", ")
        ));
    }
    let mismatched = differences.iter().any(|difference| {
        difference
            .actual
            .as_ref()
            .is_some_and(|actual| !bios_value_matches(actual, &difference.expected))
    });
    if mismatched {
        BeforeHandover::Apply
    } else {
        BeforeHandover::Reboot
    }
}

const REFUSAL_STATUSES: [u16; 2] = [400, 422];

/// Why the profile the host's instance holds could not be written, when the
/// BMC refused the write that carried it on pass `passes`; `None` for any
/// other error or a host that is not taking a profile.
pub(super) fn refused_profile(
    baseline: Option<&HostBaseline>,
    error: &PlatformError,
    passes: u32,
) -> Option<String> {
    let baseline = baseline
        .filter(|baseline| baseline.baseline.write && !baseline.baseline.enforced.is_empty())?;
    let profile = baseline.profile.as_ref()?;
    let PlatformError::Bmc { status, .. } = error else {
        return None;
    };
    if !REFUSAL_STATUSES.contains(status) {
        return None;
    }
    let refusal = error.to_string();
    let attributes = &baseline.baseline.settings.attributes;
    let setting = |name: &String| {
        attributes
            .get(name)
            .map(|value| format!("{name} = {value}"))
    };
    let mut named: Vec<String> = attributes
        .keys()
        .filter(|name| refusal.contains(name.as_str()))
        .filter_map(setting)
        .collect();
    if named.is_empty() {
        named = baseline
            .baseline
            .enforced
            .iter()
            .filter_map(setting)
            .collect();
    }
    Some(format!(
        "UEFI settings profile {} {} could not be written after {passes} passes: the BMC \
         refused {}: {refusal}",
        profile.name,
        profile.version,
        named.join(", ")
    ))
}

/// The profile settings that did not take effect after `passes` writes, as
/// the failure names them.
pub(super) fn profile_failure(
    profile: &HeldProfile,
    profile_differences: &[BiosDiff],
    passes: u32,
) -> String {
    let settings: Vec<String> = profile_differences
        .iter()
        .take(MAX_LISTED_SETTINGS)
        .map(|difference| {
            format!(
                "{} expected {}, BMC reports {}",
                difference.key,
                difference.expected,
                difference
                    .actual
                    .as_ref()
                    .map_or_else(|| "nothing".to_string(), Value::to_string)
            )
        })
        .collect();
    format!(
        "UEFI settings profile {} {} did not take effect after {passes} passes: {}",
        profile.name,
        profile.version,
        settings.join("; ")
    )
}

#[cfg(test)]
mod tests {
    use carbide_test_support::value_scenarios;
    use serde_json::json;

    use super::*;

    fn host_baseline(write: bool) -> HostBaseline {
        HostBaseline {
            hardware_class: "lenovo_thinksystem-sr675-v3".to_string(),
            version: ConfigVersion::initial(),
            baseline: Baseline {
                settings: BiosSettings::default(),
                write,
                enforced: BTreeSet::new(),
            },
            profile: None,
        }
    }

    fn profile() -> HeldProfile {
        HeldProfile {
            name: "numa-2-zones".to_string(),
            version: ConfigVersion::initial(),
        }
    }

    fn held_instance(phase: InstanceUefiSettingsPhase) -> InstanceSnapshot {
        use std::collections::HashMap;

        use model::instance::config::InstanceConfig;
        use model::instance::config::tenant_config::TenantConfig;
        use model::instance::status::InstanceStatusObservations;
        use model::instance::uefi_settings::{InstanceUefiSettings, InstanceUefiSettingsStatus};
        use model::os::{InlineIpxe, OperatingSystem, OperatingSystemVariant};
        use model::test_support::machine_snapshot::host_machine_id;
        use model::uefi_settings::{CommonUefiSettings, UefiSettingsDocument};

        let version = ConfigVersion::initial();
        let mut instance = InstanceSnapshot {
            id: uuid::Uuid::nil().into(),
            machine_id: host_machine_id().into(),
            instance_type_id: None,
            metadata: Default::default(),
            config: InstanceConfig {
                tenant: TenantConfig {
                    tenant_organization_id: "tenant-a".parse().expect("valid tenant ID"),
                    tenant_keyset_ids: Vec::new(),
                    hostname: None,
                },
                os: OperatingSystem {
                    user_data: None,
                    variant: OperatingSystemVariant::Ipxe(InlineIpxe {
                        ipxe_script: "boot".to_owned(),
                    }),
                    phone_home_enabled: false,
                    run_provisioning_instructions_on_every_boot: false,
                },
                network: Default::default(),
                infiniband: Default::default(),
                network_security_group_id: None,
                extension_services: Default::default(),
                nvlink: Default::default(),
                spxconfig: Default::default(),
                power_profile: None,
                uefi_settings_profile: Some("numa-2-zones".to_string()),
            },
            nic_firmware_snapshot: None,
            uefi_settings: None,
            uefi_settings_status: InstanceUefiSettingsStatus::default(),
            config_version: version,
            network_config_version: version,
            ib_config_version: version,
            storage_config_version: version,
            extension_services_config_version: version,
            nvlink_config_version: version,
            spx_config_version: version,
            observations: InstanceStatusObservations {
                network: HashMap::new(),
                extension_services: HashMap::new(),
                phone_home_last_contact: None,
            },
            use_custom_pxe_on_boot: false,
            custom_pxe_reboot_requested: false,
            deleted: None,
            update_network_config_request: None,
        };
        instance.uefi_settings = Some(InstanceUefiSettings {
            hardware_class: "lenovo_thinksystem-sr670".to_string(),
            baseline_version: ConfigVersion::initial(),
            baseline: UefiSettingsDocument {
                attributes: serde_json::from_value(
                    json!({"Processors_SNC": "Disabled", "Power_CStates": 2}),
                )
                .unwrap(),
            },
            profile: "numa-2-zones".to_string(),
            profile_version: ConfigVersion::initial(),
            profile_settings: CommonUefiSettings {
                settings: serde_json::from_value(json!({"numa_zones_per_socket": 2})).unwrap(),
            },
            attributes: serde_json::from_value(json!({"Processors_SNC": "SNC2"})).unwrap(),
        });
        instance.uefi_settings_status = InstanceUefiSettingsStatus {
            phase,
            ..InstanceUefiSettingsStatus::default()
        };
        instance
    }

    #[test]
    fn a_running_instance_is_compared_with_its_copy_and_never_written() {
        let running = held_baseline(&held_instance(InstanceUefiSettingsPhase::Applied))
            .expect("held settings");
        assert!(!running.baseline.write);
        assert!(running.baseline.enforced.is_empty());
        assert_eq!(
            running.baseline.settings.attributes,
            serde_json::from_value::<std::collections::BTreeMap<String, Value>>(
                json!({"Processors_SNC": "SNC2", "Power_CStates": 2})
            )
            .unwrap(),
            "the copy, not the current baseline"
        );

        let differences = [difference(
            "Processors_SNC",
            json!("SNC2"),
            Some(json!("Disabled")),
        )];
        let drift = baseline_drift(Some(&running), &differences, None).expect("drift");
        assert!(
            !drift.needs_write(),
            "drift on a tenant's host is never fixed"
        );
        assert_eq!(
            drift.message(),
            format!(
                "UEFI settings profile numa-2-zones {} with baseline {} for \
                 lenovo_thinksystem-sr670: Processors_SNC expected \"SNC2\", BMC reports \
                 \"Disabled\"",
                running.profile.as_ref().expect("held profile").version,
                running.version
            )
        );
        assert_eq!(
            drift.setting_drift(),
            [UefiSettingDrift {
                attribute: "Processors_SNC".to_string(),
                expected: json!("SNC2"),
                actual: Some(json!("Disabled")),
            }]
        );
    }

    #[test]
    fn the_copy_is_written_with_the_profile_enforced_only_while_applying() {
        let applying = held_baseline(&held_instance(InstanceUefiSettingsPhase::Applying))
            .expect("held settings");
        assert!(applying.baseline.write);
        assert_eq!(
            applying.baseline.enforced,
            BTreeSet::from(["Processors_SNC".to_string()])
        );
        let pending = held_baseline(&held_instance(InstanceUefiSettingsPhase::Pending))
            .expect("held settings");
        assert!(!pending.baseline.write);
    }

    #[test]
    fn handover_writes_only_a_profile_the_host_lacks_and_fails_on_one_it_cannot_take() {
        let keys = BTreeSet::from(["Processors_SNC".to_string()]);
        let decide = |check| {
            decide_before_handover(
                "machine-1",
                "numa-2-zones",
                ConfigVersion::initial(),
                &keys,
                check,
            )
        };
        assert_eq!(
            decide(HeldSettingsCheck::Differences(vec![])),
            BeforeHandover::Reboot
        );
        assert_eq!(
            decide(HeldSettingsCheck::Differences(vec![difference(
                "Processors_SNC",
                json!("SNC2"),
                Some(json!("Disabled")),
            )])),
            BeforeHandover::Apply
        );
        assert_eq!(
            decide(HeldSettingsCheck::Differences(vec![difference(
                "Power_CStates",
                json!(2),
                None,
            )])),
            BeforeHandover::Reboot,
            "a baseline setting the BIOS lacks is skipped, as on a free host"
        );
        let BeforeHandover::Fail(reason) =
            decide(HeldSettingsCheck::Differences(vec![difference(
                "Processors_SNC",
                json!("SNC2"),
                None,
            )]))
        else {
            panic!("a profile setting the BIOS lacks fails the instance");
        };
        assert!(
            reason.contains(
                "sets Processors_SNC, which the BIOS of machine machine-1 does not report"
            ),
            "{reason}"
        );
        let BeforeHandover::Fail(reason) =
            decide(HeldSettingsCheck::Unwritable("no BIOS driver".to_string()))
        else {
            panic!("an unwritable host fails the instance");
        };
        assert!(reason.ends_with("cannot be written on machine machine-1: no BIOS driver"));
    }

    #[test]
    fn a_refused_profile_names_the_attribute_the_value_and_the_bmc_refusal() {
        let applying = held_baseline(&held_instance(InstanceUefiSettingsPhase::Applying))
            .expect("held settings");
        let version = applying.profile.as_ref().expect("held profile").version;
        let refusal = |message: &str| PlatformError::Bmc {
            status: 400,
            message_id: Some("Base.1.8.PropertyValueNotInList".to_string()),
            message: message.to_string(),
        };

        let named = refused_profile(
            Some(&applying),
            &refusal("The value SNC2 for Processors_SNC is not in the list of acceptable values"),
            4,
        )
        .expect("a refusal");
        assert!(
            named.starts_with(&format!(
                "UEFI settings profile numa-2-zones {version} could not be written after 4 \
                 passes: the BMC refused Processors_SNC = \"SNC2\": BMC request failed with \
                 HTTP status 400"
            )),
            "{named}"
        );
        assert!(
            named.ends_with(
                "The value SNC2 for Processors_SNC is not in the list of acceptable values"
            ),
            "{named}"
        );

        let unnamed =
            refused_profile(Some(&applying), &refusal("bad request"), 1).expect("a refusal");
        assert!(
            unnamed.contains("the BMC refused Processors_SNC = \"SNC2\": "),
            "the profile's attributes stand in when the BMC names none: {unnamed}"
        );

        let running = held_baseline(&held_instance(InstanceUefiSettingsPhase::Applied))
            .expect("held settings");
        assert_eq!(
            refused_profile(Some(&running), &refusal("bad request"), 1),
            None
        );
        assert_eq!(refused_profile(None, &refusal("bad request"), 1), None);
        for other in [
            PlatformError::Unreachable,
            PlatformError::Bmc {
                status: 503,
                message_id: None,
                message: "busy".to_string(),
            },
        ] {
            assert_eq!(refused_profile(Some(&applying), &other, 1), None, "{other}");
        }
    }

    #[test]
    fn a_profile_that_does_not_take_names_its_settings() {
        let profile = profile();
        assert_eq!(
            profile_failure(
                &profile,
                &[difference(
                    "Processors_SNC",
                    json!("SNC2"),
                    Some(json!("Disabled"))
                )],
                3
            ),
            format!(
                "UEFI settings profile numa-2-zones {} did not take effect after 3 passes: \
                 Processors_SNC expected \"SNC2\", BMC reports \"Disabled\"",
                profile.version
            )
        );
    }

    fn difference(key: &str, expected: Value, actual: Option<Value>) -> BiosDiff {
        BiosDiff {
            key: key.to_string(),
            expected,
            actual,
        }
    }

    #[test]
    fn bios_values_match_across_the_types_a_bmc_reports() {
        value_scenarios!(run = |(have, want): (Value, Value)| bios_value_matches(&have, &want);
            "equal values" {
                (json!("Enabled"), json!("Enabled")) => true,
                (json!(3), json!(3)) => true,
            }
            "numbers and booleans a BMC reports as strings" {
                (json!(" 3 "), json!(3)) => true,
                (json!(3), json!("3")) => true,
                (json!("TRUE"), json!(true)) => true,
                (json!(false), json!("false")) => true,
            }
            "different values" {
                (json!("Enabled"), json!("Disabled")) => false,
                (json!("enabled"), json!("Enabled")) => false,
                (json!("x"), json!(3)) => false,
                (json!("yes"), json!(true)) => false,
            }
        );
    }

    #[test]
    fn drift_splits_mismatched_and_unreported_settings_and_ignores_equal_encodings() {
        let differences = [
            difference(
                "Memory_NUMANodesPerSocket",
                json!("NPS4"),
                Some(json!("NPS1")),
            ),
            difference("Power_CStateLimit", json!(2), Some(json!("2"))),
            difference("Typo_Setting", json!(true), None),
        ];
        let drift = baseline_drift(Some(&host_baseline(true)), &differences, None).expect("drift");
        assert_eq!(drift.mismatched, differences[..1]);
        assert_eq!(drift.unreported, differences[2..]);
        assert!(drift.needs_write());
        let message = drift.message();
        assert!(
            message.contains(r#"Memory_NUMANodesPerSocket expected "NPS4", BMC reports "NPS1""#),
            "{message}"
        );
        assert!(
            message.contains("BMC does not report Typo_Setting"),
            "{message}"
        );

        let unreported_only =
            baseline_drift(Some(&host_baseline(true)), &differences[2..], None).expect("drift");
        assert!(!unreported_only.needs_write());
        assert!(baseline_drift(Some(&host_baseline(true)), &differences[1..2], None).is_none());
    }

    #[test]
    fn hosts_that_are_not_free_and_hosts_without_a_baseline_have_no_drift() {
        let differences = [difference("Smt", json!(true), Some(json!(false)))];
        assert!(baseline_drift(Some(&host_baseline(false)), &differences, None).is_none());
        assert!(baseline_drift(None, &differences, None).is_none());
    }

    #[test]
    fn a_baseline_left_unwritten_for_an_unresolved_driver_is_reported() {
        let reason = "NICo cannot resolve a driver for console on BMC 192.0.2.10";
        let drift = baseline_drift(Some(&host_baseline(true)), &[], Some(reason)).expect("drift");
        assert!(!drift.needs_write());
        let report = drift_report(Some(&drift));
        assert_eq!(report.alerts.len(), 1);
        let alert = &report.alerts[0];
        assert_eq!(alert.id.to_string(), "UefiSettingsNotApplied");
        assert!(alert.classifications.is_empty());
        assert_eq!(
            alert.message,
            format!(
                "UEFI settings baseline {} for lenovo_thinksystem-sr675-v3: not written: {reason}",
                drift.version
            )
        );
        assert!(baseline_drift(Some(&host_baseline(false)), &[], Some(reason)).is_none());
    }

    #[test]
    fn the_alert_names_the_class_and_does_not_block_allocation() {
        let drift = baseline_drift(
            Some(&host_baseline(true)),
            &[difference("Smt", json!(true), Some(json!(false)))],
            None,
        );
        let report = drift_report(drift.as_ref());
        assert_eq!(report.source, HealthReport::UEFI_SETTINGS_SOURCE);
        assert_eq!(report.alerts.len(), 1);
        let alert = &report.alerts[0];
        assert_eq!(alert.id.to_string(), "UefiSettingsNotApplied");
        assert_eq!(alert.target.as_deref(), Some("lenovo_thinksystem-sr675-v3"));
        assert!(alert.classifications.is_empty());
        assert!(drift_report(None).alerts.is_empty());
    }

    #[test]
    fn long_drift_lists_are_cut_short() {
        let differences: Vec<BiosDiff> = (0..MAX_LISTED_SETTINGS + 3)
            .map(|index| difference(&format!("S{index:02}"), json!(1), Some(json!(0))))
            .collect();
        let message = baseline_drift(Some(&host_baseline(true)), &differences, None)
            .expect("drift")
            .message();
        assert!(message.contains("S19 expected"), "{message}");
        assert!(!message.contains("S20 expected"), "{message}");
        assert!(message.ends_with("3 more"), "{message}");
    }
}
