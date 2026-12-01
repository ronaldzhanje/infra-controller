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

//! The platform settings a host needs before it boots for provisioning: the
//! BMC's manager settings, the serial console, the BIOS settings, secure
//! boot off, and its boot interface first in the boot order, and the ones its
//! DPUs need. Each platform's drivers decide what those mean on it.

use std::collections::BTreeSet;

use bmc_backend::BackendBmc;
use bmc_platform::{
    BiosDiff, BiosSettings, BiosStatus, BootInterfaceSelector, Capability, ConsoleState,
    DriverOutcome, FixedBiosSettings, ManagerSettings, OperationReference, PlatformError,
    RshimState, SecureBootStatus, VendorJobId,
};
use bmc_runtime::ConnectedBmc;
use carbide_redfish::boot_interface::BootInterfaceTarget;
use carbide_redfish::nv_redfish::RedfishBmc;
use model::uefi_settings::unresolved_drivers_reason;
use nv_redfish::schema::computer_system::{BootSource, BootSourceOverrideEnabled, BootUpdate};
use nv_redfish::schema::secure_boot::SecureBootUpdate;

use crate::config::MachineStateHandlerSiteConfig;

mod legacy;

/// The vendor job `outcome` started, which the host must wait for before
/// restarting; other work is not waited on.
pub fn vendor_job_id(outcome: &DriverOutcome) -> Option<VendorJobId> {
    outcome.references().find_map(|reference| match reference {
        OperationReference::VendorJob { job_id, .. } => Some(job_id.clone()),
        OperationReference::RedfishTask { .. } => None,
    })
}

/// A host's UEFI settings baseline, and whether to write it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Baseline {
    pub settings: BiosSettings,
    pub write: bool,
    /// The settings that must be in effect, as the platform settings must;
    /// differences in the others only raise the alert.
    pub enforced: BTreeSet<String>,
}

/// Whether the platform settings are in effect, the baseline settings that
/// differ, and why the baseline went unwritten when a driver is unresolved.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PlatformSettingsInspection {
    pub in_effect: bool,
    pub baseline_differences: Vec<BiosDiff>,
    /// The enforced baseline settings that differ.
    pub enforced_differences: Vec<BiosDiff>,
    /// Whether every platform setting but the enforced baseline settings is
    /// in effect.
    pub others_in_effect: bool,
    pub unresolved_drivers: Option<String>,
}

/// The platform settings for one host.
struct PlatformConfig {
    bios_profile: BiosSettings,
    observed_profile: BiosSettings,
    baseline_keys: BTreeSet<String>,
    enforced_keys: BTreeSet<String>,
    unresolved_drivers: Option<String>,
    manager_profile: ManagerSettings,
    boot_interface: Option<BootInterfaceSelector>,
}

impl PlatformConfig {
    /// The settings for the host behind `bmc`, which boots from
    /// `boot_interface` when it has one.
    fn new(
        site_config: &MachineStateHandlerSiteConfig,
        bmc: &ConnectedBmc<RedfishBmc>,
        boot_interface: Option<&BootInterfaceTarget>,
        baseline: Option<&Baseline>,
    ) -> Self {
        let (site_profile, manager_profile) =
            legacy::profiles(site_config, bmc.endpoint().identity());
        let fixed = bmc.fixed_bios_attributes();
        let (bios_profile, baseline_keys) =
            overlay_baseline(site_profile, baseline, fixed.as_ref().ok());
        let observed_profile = with_baseline_values(&bios_profile, baseline, &baseline_keys);
        let enforced_keys = baseline
            .map(|baseline| {
                baseline
                    .enforced
                    .intersection(&baseline_keys)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let unresolved_drivers = baseline.and(fixed.err()).map(|unresolved| {
            let service_root = &bmc.endpoint().identity().service_root;
            let capabilities: Vec<&str> =
                unresolved.capabilities().map(Capability::as_str).collect();
            unresolved_drivers_reason(
                bmc.endpoint().address().ip(),
                service_root.vendor.as_deref(),
                service_root.product.as_deref(),
                &capabilities,
                &unresolved.to_string(),
            )
        });
        Self {
            bios_profile,
            observed_profile,
            baseline_keys,
            enforced_keys,
            unresolved_drivers,
            manager_profile,
            boot_interface: boot_interface.map(BootInterfaceSelector::from),
        }
    }

    fn writes_baseline(&self) -> bool {
        self.baseline_keys
            .iter()
            .any(|key| self.bios_profile.attributes.contains_key(key))
    }

    fn without_unreported_baseline(&mut self, status: &BiosStatus) {
        for difference in &status.differences {
            if difference.actual.is_none() && self.baseline_keys.contains(&difference.key) {
                self.bios_profile.attributes.remove(&difference.key);
            }
        }
    }
}

fn overlay_baseline(
    mut profile: BiosSettings,
    baseline: Option<&Baseline>,
    fixed: Option<&FixedBiosSettings>,
) -> (BiosSettings, BTreeSet<String>) {
    let mut baseline_keys = BTreeSet::new();
    let (Some(baseline), Some(fixed)) = (baseline, fixed) else {
        return (profile, baseline_keys);
    };
    for (key, value) in &baseline.settings.attributes {
        if fixed.covers(key) {
            continue;
        }
        profile.attributes.remove(key);
        if baseline.write {
            profile.attributes.insert(key.clone(), value.clone());
        }
        baseline_keys.insert(key.clone());
    }
    (profile, baseline_keys)
}

fn with_baseline_values(
    profile: &BiosSettings,
    baseline: Option<&Baseline>,
    baseline_keys: &BTreeSet<String>,
) -> BiosSettings {
    let mut observed = profile.clone();
    if let Some(baseline) = baseline {
        for key in baseline_keys {
            if let Some(value) = baseline.settings.attributes.get(key) {
                observed.attributes.insert(key.clone(), value.clone());
            }
        }
    }
    observed
}

/// Writes every platform setting the platform supports, in order. Settings
/// take effect on the next host restart, which must wait for the returned
/// BIOS work. Work the other writes start is not waited on.
///
/// Secure boot is written after the BIOS because a BIOS write may clear the
/// configuration work the BMC has queued. A BMC may refuse the secure boot
/// write while that BIOS work is pending; the BIOS work is still returned, and
/// secure boot is written once a later apply finds the BIOS settings in effect.
///
/// libredfish reports a host without a boot interface as an error, which
/// stands only when the host has some of its `expected_dpu_count` DPUs.
pub async fn apply(
    bmc: &BackendBmc,
    site_config: &MachineStateHandlerSiteConfig,
    boot_interface: Option<&BootInterfaceTarget>,
    expected_dpu_count: usize,
    baseline: Option<&Baseline>,
) -> Result<DriverOutcome, PlatformError> {
    match bmc {
        BackendBmc::Libredfish(client) => {
            legacy::apply(
                client.as_ref(),
                site_config,
                boot_interface,
                expected_dpu_count,
            )
            .await
        }
        BackendBmc::Drivers(bmc) => {
            apply_through_drivers(bmc, site_config, boot_interface, baseline).await
        }
    }
}

/// [`apply`] through the drivers.
pub async fn apply_through_drivers(
    bmc: &ConnectedBmc<RedfishBmc>,
    site_config: &MachineStateHandlerSiteConfig,
    boot_interface: Option<&BootInterfaceTarget>,
    baseline: Option<&Baseline>,
) -> Result<DriverOutcome, PlatformError> {
    let mut config = PlatformConfig::new(site_config, bmc, boot_interface, baseline);
    if config.writes_baseline() {
        let status = async {
            bmc.bios()?
                .status(&config.bios_profile, config.boot_interface.as_ref())
                .await
        };
        if let Some(status) = unless_unsupported(status.await.map(Some), None)? {
            config.without_unreported_baseline(&status);
        }
    }
    let apply_settings = async {
        bmc.bmc_control()?
            .apply_settings(&config.manager_profile)
            .await
    };
    let setup_console = async { bmc.console()?.setup().await };
    let apply_bios = async {
        bmc.bios()?
            .apply(&config.bios_profile, config.boot_interface.as_ref())
            .await
    };
    let disable_secure_boot = async {
        if bmc.secure_boot()?.status().await? != SecureBootStatus::Enabled {
            return Ok(DriverOutcome::complete());
        }
        bmc.secure_boot()?
            .set(
                &SecureBootUpdate::builder()
                    .with_secure_boot_enable(false)
                    .build(),
            )
            .await
    };
    unless_unsupported(apply_settings.await, DriverOutcome::complete())?;
    unless_unsupported(setup_console.await, DriverOutcome::complete())?;
    let bios = unless_unsupported(apply_bios.await, DriverOutcome::complete())?;
    after_pending_bios(
        bios,
        unless_unsupported(disable_secure_boot.await, DriverOutcome::complete()),
    )
}

/// The `bios` work `apply` returns once the secure boot write that followed
/// it answered `secure_boot`. A failed write fails `apply` only when no BIOS
/// work is pending, since failing would lose the work the host must wait for.
fn after_pending_bios(
    bios: DriverOutcome,
    secure_boot: Result<DriverOutcome, PlatformError>,
) -> Result<DriverOutcome, PlatformError> {
    match secure_boot {
        Err(error) if matches!(bios, DriverOutcome::Accepted { .. }) => {
            tracing::warn!(
                %error,
                "disabling secure boot failed while BIOS work is pending; a later apply retries it"
            );
            Ok(bios)
        }
        secure_boot => secure_boot.map(|_| bios),
    }
}

/// Whether every platform setting the platform reports is in effect.
pub(crate) async fn inspect(
    bmc: &BackendBmc,
    site_config: &MachineStateHandlerSiteConfig,
    boot_interface: Option<&BootInterfaceTarget>,
    baseline: Option<&Baseline>,
) -> Result<PlatformSettingsInspection, PlatformError> {
    let bmc = match bmc {
        BackendBmc::Libredfish(client) => {
            let in_effect = legacy::in_effect(client.as_ref(), boot_interface).await?;
            return Ok(PlatformSettingsInspection {
                in_effect,
                others_in_effect: in_effect,
                ..PlatformSettingsInspection::default()
            });
        }
        BackendBmc::Drivers(bmc) => bmc,
    };
    let config = PlatformConfig::new(site_config, bmc, boot_interface, baseline);
    let secure_boot_disabled =
        async { Ok(bmc.secure_boot()?.status().await? == SecureBootStatus::Disabled) };
    let settings_applied = async { Ok(bmc.bmc_control()?.settings_status().await?.is_applied) };
    let console_enabled =
        async { Ok(bmc.console()?.status().await?.state == ConsoleState::Enabled) };
    let bios_status = async {
        bmc.bios()?
            .status(&config.observed_profile, config.boot_interface.as_ref())
            .await
            .map(Some)
    };
    let others_in_effect = unless_unsupported(secure_boot_disabled.await, true)?
        && unless_unsupported(settings_applied.await, true)?
        && unless_unsupported(console_enabled.await, true)?;
    let bios = match unless_unsupported(bios_status.await, None)? {
        Some(status) => {
            split_baseline_differences(status, &config.baseline_keys, &config.enforced_keys)
        }
        None => SplitDifferences {
            others_applied: true,
            ..SplitDifferences::default()
        },
    };
    let others_in_effect = others_in_effect && bios.others_applied;
    Ok(PlatformSettingsInspection {
        in_effect: others_in_effect && bios.enforced.is_empty(),
        baseline_differences: bios.baseline,
        enforced_differences: bios.enforced,
        others_in_effect,
        unresolved_drivers: config.unresolved_drivers,
    })
}

#[derive(Debug, Default, Eq, PartialEq)]
struct SplitDifferences {
    others_applied: bool,
    baseline: Vec<BiosDiff>,
    enforced: Vec<BiosDiff>,
}

fn split_baseline_differences(
    status: BiosStatus,
    baseline_keys: &BTreeSet<String>,
    enforced_keys: &BTreeSet<String>,
) -> SplitDifferences {
    let (enforced, rest): (Vec<BiosDiff>, Vec<BiosDiff>) = status
        .differences
        .into_iter()
        .partition(|difference| enforced_keys.contains(&difference.key));
    let (baseline, others): (Vec<BiosDiff>, Vec<BiosDiff>) = rest
        .into_iter()
        .partition(|difference| baseline_keys.contains(&difference.key));
    let others_applied =
        others.is_empty() && (status.is_applied || !baseline.is_empty() || !enforced.is_empty());
    SplitDifferences {
        others_applied,
        baseline,
        enforced,
    }
}

/// What NICo can tell of an instance's held UEFI settings on its host.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum HeldSettingsCheck {
    /// The held settings the BIOS reports with another value or not at all.
    Differences(Vec<BiosDiff>),
    /// NICo cannot write UEFI settings on this host, and why.
    Unwritable(String),
}

/// Compares the settings an instance holds with what the BIOS of the host
/// behind `bmc` reports, leaving out settings its drivers own.
pub(crate) async fn held_settings_differences(
    bmc: &BackendBmc,
    held: &BiosSettings,
) -> Result<HeldSettingsCheck, PlatformError> {
    let bmc = match bmc {
        BackendBmc::Libredfish(_) => {
            return Ok(HeldSettingsCheck::Unwritable(
                "this site uses the libredfish BMC backend, which does not write UEFI settings \
                 profiles; set bmc_backend = \"drivers\""
                    .to_string(),
            ));
        }
        BackendBmc::Drivers(bmc) => bmc,
    };
    let fixed = match bmc.fixed_bios_attributes() {
        Ok(fixed) => fixed,
        Err(unresolved) => {
            let service_root = &bmc.endpoint().identity().service_root;
            let capabilities: Vec<&str> =
                unresolved.capabilities().map(Capability::as_str).collect();
            return Ok(HeldSettingsCheck::Unwritable(unresolved_drivers_reason(
                bmc.endpoint().address().ip(),
                service_root.vendor.as_deref(),
                service_root.product.as_deref(),
                &capabilities,
                &unresolved.to_string(),
            )));
        }
    };
    let expected = BiosSettings {
        attributes: held
            .attributes
            .iter()
            .filter(|(name, _)| !fixed.covers(name))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect(),
    };
    let bios = match bmc.bios().map_err(PlatformError::from) {
        Ok(bios) => bios,
        Err(PlatformError::Unsupported) => {
            return Ok(HeldSettingsCheck::Unwritable(format!(
                "NICo has no BIOS driver for BMC {}",
                bmc.endpoint().address().ip()
            )));
        }
        Err(error) => return Err(error),
    };
    let status = bios.status(&expected, None).await?;
    Ok(HeldSettingsCheck::Differences(
        status
            .differences
            .into_iter()
            .filter(|difference| expected.attributes.contains_key(&difference.key))
            .collect(),
    ))
}

/// Discards the BIOS settings staged on the host behind `bmc` for its next
/// restart. UEFI settings profiles are written through the drivers only, so
/// libredfish has nothing to discard.
pub(crate) async fn clear_pending_bios(bmc: &BackendBmc) -> Result<(), PlatformError> {
    let BackendBmc::Drivers(bmc) = bmc else {
        return Ok(());
    };
    unless_unsupported(
        async { bmc.bios()?.clear_pending().await }.await,
        DriverOutcome::complete(),
    )?;
    Ok(())
}

/// Puts `boot_interface`'s HTTP boot option first in the host's persistent
/// boot order. The order takes effect on the next host restart, which must
/// wait for the returned work. See [`apply`] for `expected_dpu_count`.
pub async fn configure_boot_order(
    bmc: &BackendBmc,
    boot_interface: &BootInterfaceTarget,
    expected_dpu_count: usize,
) -> Result<DriverOutcome, PlatformError> {
    match bmc {
        BackendBmc::Libredfish(client) => {
            legacy::configure_boot_order(client.as_ref(), boot_interface, expected_dpu_count).await
        }
        BackendBmc::Drivers(bmc) => configure_boot_order_through_drivers(bmc, boot_interface).await,
    }
}

/// [`configure_boot_order`] through the drivers.
pub async fn configure_boot_order_through_drivers(
    bmc: &ConnectedBmc<RedfishBmc>,
    boot_interface: &BootInterfaceTarget,
) -> Result<DriverOutcome, PlatformError> {
    bmc.boot_order()?
        .configure(&BootInterfaceSelector::from(boot_interface))
        .await
}

/// Whether `boot_interface`'s HTTP boot option is first in the host's boot
/// order. Unlike the other settings, a platform without boot order support is
/// an error: the host could not boot for provisioning.
pub(crate) async fn boot_order_in_effect(
    bmc: &BackendBmc,
    boot_interface: &BootInterfaceTarget,
) -> Result<bool, PlatformError> {
    match bmc {
        BackendBmc::Libredfish(client) => {
            legacy::boot_order_in_effect(client.as_ref(), boot_interface).await
        }
        BackendBmc::Drivers(bmc) => Ok(bmc
            .boot_order()?
            .status(&BootInterfaceSelector::from(boot_interface))
            .await?
            .is_configured()),
    }
}

/// What a DPU's BIOS reports of the DPU's platform settings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DpuSettings {
    InEffect,
    Pending,
    /// The BIOS reports none of them, as before the DPU's UEFI finishes POST.
    Unreported,
}

impl From<&BiosStatus> for DpuSettings {
    fn from(status: &BiosStatus) -> Self {
        if status.is_applied {
            Self::InEffect
        } else if !status.differences.is_empty()
            && status.differences.iter().all(|diff| diff.actual.is_none())
        {
            Self::Unreported
        } else {
            Self::Pending
        }
    }
}

/// Writes a DPU's platform settings: its BIOS settings, the host's rshim
/// access off, and one UEFI HTTP boot. The BIOS settings take effect on the
/// next DPU restart.
pub(crate) async fn apply_dpu(
    bmc: &BackendBmc,
    site_config: &MachineStateHandlerSiteConfig,
) -> Result<(), PlatformError> {
    let bmc = match bmc {
        BackendBmc::Libredfish(client) => {
            return legacy::apply(client.as_ref(), site_config, None, 1)
                .await
                .map(drop);
        }
        BackendBmc::Drivers(bmc) => bmc,
    };
    let apply_bios = async { bmc.bios()?.apply(&BiosSettings::default(), None).await };
    let disable_host_rshim = async { bmc.dpu()?.set_host_rshim(RshimState::Disabled).await };
    unless_unsupported(apply_bios.await, DriverOutcome::complete())?;
    unless_unsupported(disable_host_rshim.await, DriverOutcome::complete())?;
    unless_unsupported(set_http_boot_once(bmc).await, DriverOutcome::complete())?;
    Ok(())
}

/// Boots the DPU behind `bmc` from UEFI HTTP once, on its next restart.
pub(crate) async fn boot_http_once(bmc: &BackendBmc) -> Result<(), PlatformError> {
    match bmc {
        BackendBmc::Libredfish(client) => legacy::boot_http_once(client.as_ref()).await,
        BackendBmc::Drivers(bmc) => set_http_boot_once(bmc).await.map(drop),
    }
}

async fn set_http_boot_once(
    bmc: &ConnectedBmc<RedfishBmc>,
) -> Result<DriverOutcome, PlatformError> {
    bmc.boot_order()?
        .set_override(
            &BootUpdate::builder()
                .with_boot_source_override_target(BootSource::UefiHttp)
                .with_boot_source_override_enabled(BootSourceOverrideEnabled::Once)
                .build(),
        )
        .await
}

/// What the DPU behind `bmc` reports of its platform settings.
pub(crate) async fn dpu_settings(bmc: &BackendBmc) -> Result<DpuSettings, PlatformError> {
    let bmc = match bmc {
        BackendBmc::Libredfish(client) => return legacy::dpu_settings(client.as_ref()).await,
        BackendBmc::Drivers(bmc) => bmc,
    };
    let status = async {
        bmc.bios()?
            .status(&BiosSettings::default(), None)
            .await
            .map(|status| DpuSettings::from(&status))
    };
    unless_unsupported(status.await, DpuSettings::InEffect)
}

/// A setting the platform does not support has nothing to write and nothing
/// to check, so it yields `fallback`.
fn unless_unsupported<T>(
    result: Result<T, PlatformError>,
    fallback: T,
) -> Result<T, PlatformError> {
    match result {
        Err(PlatformError::Unsupported) => Ok(fallback),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use bmc_backend::idrac_job;
    use bmc_platform::BiosDiff;
    use carbide_test_support::value_scenarios;
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn a_failed_secure_boot_write_keeps_pending_bios_work() {
        let job = || {
            DriverOutcome::accepted(idrac_job(
                VendorJobId::new("JID_42".to_string()).expect("nonempty"),
            ))
        };
        let refused = || PlatformError::NotReady {
            message: "SYS011".to_string(),
        };
        value_scenarios!(run = |(bios, secure_boot)| after_pending_bios(bios, secure_boot);
            "the secure boot write succeeds" {
                (job(), Ok(DriverOutcome::complete())) => Ok(job()),
                (DriverOutcome::complete(), Ok(DriverOutcome::complete()))
                    => Ok(DriverOutcome::complete()),
            }
            "the secure boot write fails" {
                (job(), Err(refused())) => Ok(job()),
                (DriverOutcome::complete(), Err(refused())) => Err(refused()),
            }
        );
    }

    #[test]
    fn only_vendor_jobs_are_waited_on() {
        let job = || VendorJobId::new("JID_42".to_string()).expect("nonempty");
        let task = || OperationReference::RedfishTask {
            uri: "/redfish/v1/TaskService/Tasks/1".to_string().into(),
            retry_after_seconds: None,
            task: None,
        };
        value_scenarios!(run = |outcome: DriverOutcome| vendor_job_id(&outcome);
            "no vendor job" {
                DriverOutcome::complete() => None,
                DriverOutcome::accepted(task()) => None,
            }
            "a vendor job among other work" {
                DriverOutcome::accepted(task()).merge(DriverOutcome::accepted(idrac_job(job())))
                    => Some(job()),
            }
        );
    }

    /// A DPU's settings from a BIOS whose differing attributes report `actual`.
    fn reporting(actual: Vec<Option<Value>>) -> DpuSettings {
        let differences: Vec<_> = actual
            .into_iter()
            .map(|actual| BiosDiff {
                key: "HostPrivilegeLevel".to_string(),
                expected: json!("Restricted"),
                actual,
            })
            .collect();
        DpuSettings::from(&BiosStatus {
            is_applied: differences.is_empty(),
            differences,
        })
    }

    #[test]
    fn dpu_settings_follow_what_the_bios_reports() {
        value_scenarios!(reporting:
            "every setting in effect" {
                vec![] => DpuSettings::InEffect,
            }
            "a reported setting differs" {
                vec![Some(json!("Privileged"))] => DpuSettings::Pending,
                vec![Some(json!("Privileged")), None] => DpuSettings::Pending,
            }
            "no setting reported" {
                vec![None, None] => DpuSettings::Unreported,
            }
        );
    }

    fn settings(attributes: Value) -> BiosSettings {
        serde_json::from_value(json!({ "attributes": attributes })).expect("settings")
    }

    fn fixed() -> FixedBiosSettings {
        FixedBiosSettings::new([
            bmc_platform::BiosAttributePattern::Exact("BootModes_SystemBootMode"),
            bmc_platform::BiosAttributePattern::Prefix("IPv4HTTPSupport"),
        ])
    }

    #[test]
    fn the_baseline_overlays_site_config_one_setting_at_a_time_without_fixed_settings() {
        let site = settings(json!({"Numa": "NPS1", "Smt": "Enabled", "PowerProfile": "Max"}));
        let baseline = Baseline {
            settings: settings(json!({
                "Numa": "NPS4",
                "CState": 2,
                "BootModes_SystemBootMode": "LegacyMode",
                "IPv4HTTPSupport_009F": "Disabled",
            })),
            write: true,
            enforced: BTreeSet::new(),
        };

        let (profile, keys) = overlay_baseline(site.clone(), Some(&baseline), Some(&fixed()));
        assert_eq!(
            profile,
            settings(json!({"Numa": "NPS4", "Smt": "Enabled", "PowerProfile": "Max", "CState": 2}))
        );
        assert_eq!(
            keys,
            BTreeSet::from(["CState".to_string(), "Numa".to_string()])
        );

        let (profile, keys) = overlay_baseline(
            site.clone(),
            Some(&Baseline {
                write: false,
                ..baseline.clone()
            }),
            Some(&fixed()),
        );
        assert_eq!(
            profile,
            settings(json!({"Smt": "Enabled", "PowerProfile": "Max"})),
            "a host that is not free gets neither the baseline nor site config for its settings"
        );
        assert_eq!(keys.len(), 2);

        let running = Baseline {
            write: false,
            ..baseline.clone()
        };
        let (written, keys) = overlay_baseline(site.clone(), Some(&running), Some(&fixed()));
        assert_eq!(
            with_baseline_values(&written, Some(&running), &keys),
            settings(json!({"Numa": "NPS4", "Smt": "Enabled", "PowerProfile": "Max", "CState": 2})),
            "a host that is not free is still compared with the settings it should have"
        );

        assert_eq!(
            overlay_baseline(site.clone(), None, Some(&fixed())),
            (site.clone(), BTreeSet::new())
        );
        assert_eq!(
            overlay_baseline(site.clone(), Some(&baseline), None),
            (site, BTreeSet::new()),
            "a host whose fixed settings are unknown keeps site config"
        );
    }

    #[test]
    fn baseline_drift_never_fails_the_in_effect_check() {
        let keys = BTreeSet::from(["Numa".to_string()]);
        let difference = |key: &str| BiosDiff {
            key: key.to_string(),
            expected: json!("x"),
            actual: Some(json!("y")),
        };
        let status = |differences: Vec<BiosDiff>| BiosStatus {
            is_applied: differences.is_empty(),
            differences,
        };
        value_scenarios!(run = |differences: Vec<&str>| {
            let split = split_baseline_differences(
                status(differences.into_iter().map(difference).collect()),
                &keys,
                &BTreeSet::new(),
            );
            (split.others_applied && split.enforced.is_empty(), split.baseline.len())
        };
            "only the baseline drifted" { vec!["Numa"] => (true, 1) }
            "site config drifted too" { vec!["Numa", "Smt"] => (false, 1) }
            "only site config drifted" { vec!["Smt"] => (false, 0) }
            "nothing drifted" { vec![] => (true, 0) }
        );
        assert_eq!(
            split_baseline_differences(
                BiosStatus {
                    is_applied: false,
                    differences: vec![],
                },
                &keys,
                &BTreeSet::new(),
            ),
            SplitDifferences::default()
        );
    }

    #[test]
    fn enforced_profile_settings_must_be_in_effect() {
        let keys = BTreeSet::from(["Numa".to_string(), "Snc".to_string()]);
        let enforced = BTreeSet::from(["Snc".to_string()]);
        let difference = |key: &str| BiosDiff {
            key: key.to_string(),
            expected: json!("x"),
            actual: Some(json!("y")),
        };
        value_scenarios!(run = |differences: Vec<&str>| {
            let split = split_baseline_differences(
                BiosStatus {
                    is_applied: differences.is_empty(),
                    differences: differences.into_iter().map(difference).collect(),
                },
                &keys,
                &enforced,
            );
            (split.others_applied, split.baseline.len(), split.enforced.len())
        };
            "only the profile is pending" { vec!["Snc"] => (true, 0, 1) }
            "the profile and the baseline differ" { vec!["Snc", "Numa"] => (true, 1, 1) }
            "site config differs too" { vec!["Snc", "Smt"] => (false, 0, 1) }
            "nothing differs" { vec![] => (true, 0, 0) }
        );
    }

    #[test]
    fn baseline_settings_the_bmc_does_not_report_are_not_written() {
        let mut config = PlatformConfig {
            bios_profile: settings(json!({"Numa": "NPS4", "Typo": true, "Smt": "Enabled"})),
            observed_profile: BiosSettings::default(),
            baseline_keys: BTreeSet::from(["Numa".to_string(), "Typo".to_string()]),
            enforced_keys: BTreeSet::new(),
            unresolved_drivers: None,
            manager_profile: ManagerSettings::default(),
            boot_interface: None,
        };
        assert!(config.writes_baseline());
        config.without_unreported_baseline(&BiosStatus {
            is_applied: false,
            differences: ["Numa", "Typo", "Smt"]
                .into_iter()
                .map(|key| BiosDiff {
                    key: key.to_string(),
                    expected: json!(true),
                    actual: (key == "Numa").then(|| json!("NPS1")),
                })
                .collect(),
        });
        assert_eq!(
            config.bios_profile,
            settings(json!({"Numa": "NPS4", "Smt": "Enabled"})),
            "an unreported site config setting is the driver's to judge"
        );
    }
}
