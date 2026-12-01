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

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use chrono::{DateTime, Utc};
use config_version::ConfigVersion;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::FromRow;

use crate::ConfigValidationError;
use crate::attestation::profile::{ANY_HARDWARE_CLASS, validate_hardware_class};
use crate::site_explorer::is_unidentified_hardware_class;

pub const MAX_UEFI_SETTINGS: usize = 512;
pub const MAX_UEFI_SETTING_NAME_BYTES: usize = 128;
pub const MAX_UEFI_SETTING_STRING_BYTES: usize = 256;
/// The longest profile name, in bytes.
pub const MAX_UEFI_SETTINGS_PROFILE_NAME_BYTES: usize = 63;
/// The most hardware classes one profile supports.
pub const MAX_UEFI_SETTINGS_PROFILE_HARDWARE_CLASSES: usize = 64;

/// UEFI settings by attribute name, as a baseline stores them.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct UefiSettingsDocument {
    pub attributes: BTreeMap<String, Value>,
}

impl UefiSettingsDocument {
    /// Checks the number of settings, their names and their values.
    pub fn validate(&self) -> Result<(), ConfigValidationError> {
        validate_settings("a UEFI settings baseline", &self.attributes)
    }

    /// The `keys` this document does not set.
    pub fn uncovered_keys<'a>(&self, keys: impl IntoIterator<Item = &'a str>) -> BTreeSet<&'a str> {
        keys.into_iter()
            .filter(|key| !self.attributes.contains_key(*key))
            .collect()
    }
}

/// UEFI settings by common name, as a profile stores them.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CommonUefiSettings {
    pub settings: BTreeMap<String, Value>,
}

impl CommonUefiSettings {
    /// Checks the number of settings, their names and their values. Whether
    /// each name is a common setting is the API's to judge, since the drivers
    /// own the list.
    pub fn validate(&self) -> Result<(), ConfigValidationError> {
        validate_settings("a UEFI settings profile", &self.settings)
    }
}

fn validate_settings(
    what: &str,
    settings: &BTreeMap<String, Value>,
) -> Result<(), ConfigValidationError> {
    if settings.is_empty() {
        return Err(ConfigValidationError::invalid_value(format!(
            "{what} needs at least one setting"
        )));
    }
    if settings.len() > MAX_UEFI_SETTINGS {
        return Err(ConfigValidationError::invalid_value(format!(
            "{what} holds at most {MAX_UEFI_SETTINGS} settings, not {}",
            settings.len()
        )));
    }
    for (name, value) in settings {
        validate_setting_name(name)?;
        validate_setting_value(name, value)?;
    }
    Ok(())
}

fn validate_setting_name(name: &str) -> Result<(), ConfigValidationError> {
    if name.is_empty() || name.len() > MAX_UEFI_SETTING_NAME_BYTES {
        return Err(ConfigValidationError::invalid_value(format!(
            "UEFI setting name '{name}' must be 1 to {MAX_UEFI_SETTING_NAME_BYTES} bytes"
        )));
    }
    if name
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(ConfigValidationError::invalid_value(format!(
            "UEFI setting name '{}' must not contain whitespace or control characters",
            name.escape_debug()
        )));
    }
    Ok(())
}

fn validate_setting_value(name: &str, value: &Value) -> Result<(), ConfigValidationError> {
    match value {
        Value::Bool(_) => Ok(()),
        Value::Number(number) if number.is_i64() => Ok(()),
        Value::String(text) if text.len() <= MAX_UEFI_SETTING_STRING_BYTES => Ok(()),
        Value::String(_) => Err(ConfigValidationError::invalid_value(format!(
            "UEFI setting '{name}' has a string longer than {MAX_UEFI_SETTING_STRING_BYTES} bytes"
        ))),
        _ => Err(ConfigValidationError::invalid_value(format!(
            "UEFI setting '{name}' must be a string, a boolean or an integer, not {value}"
        ))),
    }
}

/// Checks that `hardware_class` names one identified hardware class.
pub fn validate_baseline_hardware_class(hardware_class: &str) -> Result<(), ConfigValidationError> {
    if hardware_class == ANY_HARDWARE_CLASS {
        return Err(ConfigValidationError::invalid_value(format!(
            "a UEFI settings baseline is for one hardware class, not '{ANY_HARDWARE_CLASS}'"
        )));
    }
    if is_unidentified_hardware_class(hardware_class) {
        return Err(ConfigValidationError::invalid_value(format!(
            "hardware class '{hardware_class}' stands for BMCs that report neither manufacturer \
             nor model, so it names no single hardware type"
        )));
    }
    validate_hardware_class(hardware_class)
}

/// The keys of the current and held profile versions that `baseline` does not set.
pub fn uncovered_profile_keys<'a>(
    baseline: &UefiSettingsDocument,
    current_versions: &'a [BTreeSet<String>],
    held_versions: &'a [BTreeSet<String>],
) -> BTreeSet<&'a str> {
    baseline.uncovered_keys(
        current_versions
            .iter()
            .chain(held_versions)
            .flatten()
            .map(String::as_str),
    )
}

/// Checks that `name` is 1 to [`MAX_UEFI_SETTINGS_PROFILE_NAME_BYTES`] bytes
/// of lowercase letters, digits and `-`, starting and ending with a letter or
/// digit.
pub fn validate_profile_name(name: &str) -> Result<(), ConfigValidationError> {
    let well_formed = (1..=MAX_UEFI_SETTINGS_PROFILE_NAME_BYTES).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-');
    if well_formed {
        return Ok(());
    }
    Err(ConfigValidationError::invalid_value(format!(
        "UEFI settings profile name '{}' must be 1 to {MAX_UEFI_SETTINGS_PROFILE_NAME_BYTES} \
         bytes of lowercase letters, digits and '-', starting and ending with a letter or digit",
        name.escape_debug()
    )))
}

/// Checks that a profile names 1 to [`MAX_UEFI_SETTINGS_PROFILE_HARDWARE_CLASSES`]
/// distinct, identified hardware classes.
pub fn validate_profile_hardware_classes(
    hardware_classes: &[String],
) -> Result<(), ConfigValidationError> {
    if hardware_classes.is_empty() {
        return Err(ConfigValidationError::invalid_value(
            "a UEFI settings profile needs at least one hardware class",
        ));
    }
    if hardware_classes.len() > MAX_UEFI_SETTINGS_PROFILE_HARDWARE_CLASSES {
        return Err(ConfigValidationError::invalid_value(format!(
            "a UEFI settings profile supports at most \
             {MAX_UEFI_SETTINGS_PROFILE_HARDWARE_CLASSES} hardware classes, not {}",
            hardware_classes.len()
        )));
    }
    let mut seen = BTreeSet::new();
    for hardware_class in hardware_classes {
        validate_baseline_hardware_class(hardware_class)?;
        if !seen.insert(hardware_class.as_str()) {
            return Err(ConfigValidationError::invalid_value(format!(
                "hardware class '{hardware_class}' is listed more than once"
            )));
        }
    }
    Ok(())
}

/// The UEFI settings baseline stored for one hardware class.
#[derive(Clone, Debug, FromRow)]
pub struct UefiSettingsBaseline {
    pub hardware_class: String,
    pub version: ConfigVersion,
    #[sqlx(json)]
    pub settings: UefiSettingsDocument,
    pub updated_at: DateTime<Utc>,
    pub updated_by: String,
}

/// A request to create a baseline.
#[derive(Clone, Debug)]
pub struct NewUefiSettingsBaseline {
    pub hardware_class: String,
    pub settings: UefiSettingsDocument,
}

/// A request to replace a baseline's settings.
#[derive(Clone, Debug)]
pub struct UpdateUefiSettingsBaseline {
    pub hardware_class: String,
    pub settings: UefiSettingsDocument,
    pub if_version_match: Option<ConfigVersion>,
}

/// A request to delete a baseline.
#[derive(Clone, Debug)]
pub struct DeleteUefiSettingsBaseline {
    pub hardware_class: String,
    pub if_version_match: Option<ConfigVersion>,
}

/// A UEFI settings profile: settings by common name for the hardware classes
/// it supports.
#[derive(Clone, Debug, FromRow)]
pub struct UefiSettingsProfile {
    pub name: String,
    pub version: ConfigVersion,
    /// Sorted hardware classes.
    pub hardware_classes: Vec<String>,
    #[sqlx(json)]
    pub settings: CommonUefiSettings,
    pub updated_at: DateTime<Utc>,
    pub updated_by: String,
}

/// A request to create a profile.
#[derive(Clone, Debug)]
pub struct NewUefiSettingsProfile {
    pub name: String,
    pub hardware_classes: Vec<String>,
    pub settings: CommonUefiSettings,
}

/// A request to replace a profile's hardware classes and settings.
#[derive(Clone, Debug)]
pub struct UpdateUefiSettingsProfile {
    pub name: String,
    pub hardware_classes: Vec<String>,
    pub settings: CommonUefiSettings,
    pub if_version_match: Option<ConfigVersion>,
}

/// A request to delete a profile.
#[derive(Clone, Debug)]
pub struct DeleteUefiSettingsProfile {
    pub name: String,
    pub if_version_match: Option<ConfigVersion>,
}

/// Why NICo cannot tell which UEFI settings its drivers own on the BMC at
/// `address`, and how to fix it.
pub fn unresolved_drivers_reason(
    address: IpAddr,
    vendor: Option<&str>,
    model: Option<&str>,
    capabilities: &[&str],
    cause: &str,
) -> String {
    let capabilities = capabilities.join(", ");
    format!(
        "NICo cannot resolve a driver for {capabilities} on BMC {address} (vendor {}, model {}): \
         {cause}. Add a bmc_driver_rules entry that selects a driver for {capabilities}; \
         `nico-admin-cli site-explorer drivers {address}` shows how each driver was chosen",
        vendor.unwrap_or("unknown"),
        model.unwrap_or("unknown"),
    )
}

#[cfg(test)]
mod tests {
    use carbide_test_support::value_scenarios;
    use serde_json::json;

    use super::*;

    fn document(attributes: Value) -> UefiSettingsDocument {
        UefiSettingsDocument {
            attributes: serde_json::from_value(attributes).expect("an object"),
        }
    }

    #[test]
    fn documents_hold_named_strings_booleans_and_integers() {
        value_scenarios!(run = |attributes: Value| document(attributes).validate().is_ok();
            "accepted" {
                json!({"NumaNodesPerSocket": "4"}) => true,
                json!({"EgmEnable": true, "CStateLimit": 2, "Mode_00A1": "x"}) => true,
                json!({"Negative": -1}) => true,
                json!({"Max": "x".repeat(MAX_UEFI_SETTING_STRING_BYTES)}) => true,
                json!({"n".repeat(MAX_UEFI_SETTING_NAME_BYTES): "x"}) => true,
            }
            "refused" {
                json!({}) => false,
                json!({"Fraction": 1.5}) => false,
                json!({"TooBig": u64::MAX}) => false,
                json!({"Null": null}) => false,
                json!({"List": ["a"]}) => false,
                json!({"Object": {"a": 1}}) => false,
                json!({"Long": "x".repeat(MAX_UEFI_SETTING_STRING_BYTES + 1)}) => false,
                json!({"n".repeat(MAX_UEFI_SETTING_NAME_BYTES + 1): "x"}) => false,
                json!({"": "x"}) => false,
                json!({"Has Space": "x"}) => false,
                json!({"Tab\tName": "x"}) => false,
                json!({"Bell\u{7}": "x"}) => false,
            }
        );
    }

    #[test]
    fn a_document_holds_at_most_the_setting_limit() {
        let full: BTreeMap<String, Value> = (0..MAX_UEFI_SETTINGS)
            .map(|index| (format!("Setting{index}"), json!(true)))
            .collect();
        let mut over = full.clone();
        over.insert("OneMore".to_string(), json!(true));
        assert!(UefiSettingsDocument { attributes: full }.validate().is_ok());
        assert!(
            UefiSettingsDocument { attributes: over }
                .validate()
                .is_err()
        );
    }

    #[test]
    fn baselines_name_one_identified_hardware_class() {
        value_scenarios!(run = |class: &str| validate_baseline_hardware_class(class).is_ok();
            "accepted" {
                "dell-inc_poweredge-r750" => true,
                "lenovo_thinksystem-sr675-v3" => true,
                "unknown_sr650" => true,
                "lenovo_nomodel" => true,
            }
            "refused" {
                "any" => false,
                "unknown_nomodel" => false,
                "Dell_R750" => false,
                "dell" => false,
                "" => false,
            }
        );
    }

    #[test]
    fn profile_settings_hold_named_strings_booleans_and_integers() {
        let profile = |settings: Value| CommonUefiSettings {
            settings: serde_json::from_value(settings).expect("an object"),
        };
        assert!(
            profile(json!({"numa_zones_per_socket": 4, "grace_egm": false}))
                .validate()
                .is_ok()
        );
        for refused in [
            json!({}),
            json!({"numa_zones_per_socket": 1.5}),
            json!({"grace_egm": null}),
            json!({"has space": true}),
        ] {
            assert!(profile(refused.clone()).validate().is_err(), "{refused}");
        }
        assert_eq!(
            profile(json!({})).validate().unwrap_err().to_string(),
            "invalid value: a UEFI settings profile needs at least one setting"
        );
    }

    #[test]
    fn profile_names_are_lowercase_words_joined_by_dashes() {
        value_scenarios!(run = |name: &str| validate_profile_name(name).is_ok();
            "accepted" {
                "numa-4-zones" => true,
                "egm-off" => true,
                "a" => true,
                "7" => true,
            }
            "refused" {
                "" => false,
                "-numa" => false,
                "numa-" => false,
                "Numa" => false,
                "numa_4" => false,
                "numa 4" => false,
                "numa.4" => false,
            }
        );
        let longest = "n".repeat(MAX_UEFI_SETTINGS_PROFILE_NAME_BYTES);
        assert!(validate_profile_name(&longest).is_ok());
        assert!(validate_profile_name(&format!("{longest}n")).is_err());
    }

    #[test]
    fn profiles_support_distinct_identified_hardware_classes() {
        let classes =
            |names: &[&str]| -> Vec<String> { names.iter().map(|name| name.to_string()).collect() };
        assert!(
            validate_profile_hardware_classes(&classes(&[
                "dell-inc_poweredge-r750",
                "lenovo_thinksystem-sr680a-v3",
            ]))
            .is_ok()
        );
        for refused in [
            classes(&[]),
            classes(&["any"]),
            classes(&["unknown_nomodel"]),
            classes(&["Dell_R750"]),
            classes(&["dell-inc_poweredge-r750", "dell-inc_poweredge-r750"]),
        ] {
            assert!(
                validate_profile_hardware_classes(&refused).is_err(),
                "{refused:?}"
            );
        }
        let too_many: Vec<String> = (0..=MAX_UEFI_SETTINGS_PROFILE_HARDWARE_CLASSES)
            .map(|index| format!("vendor_model-{index}"))
            .collect();
        assert!(validate_profile_hardware_classes(&too_many).is_err());
        assert!(validate_profile_hardware_classes(&too_many[1..]).is_ok());
    }

    #[test]
    fn coverage_counts_current_and_held_profile_versions() {
        let baseline = document(json!({"NumaNodesPerSocket": "1", "EgmEnable": false}));
        let keys = |names: &[&str]| -> BTreeSet<String> {
            names.iter().map(|name| name.to_string()).collect()
        };
        let current = [keys(&["NumaNodesPerSocket"]), keys(&["EgmEnable"])];
        let held = [keys(&["NumaNodesPerSocket", "SncMode"])];

        assert!(uncovered_profile_keys(&baseline, &current, &[]).is_empty());
        assert_eq!(
            uncovered_profile_keys(&baseline, &current, &held),
            BTreeSet::from(["SncMode"])
        );
        assert_eq!(
            uncovered_profile_keys(&baseline, &[keys(&["EgmEnable", "Smt"])], &held),
            BTreeSet::from(["SncMode", "Smt"])
        );
        assert!(uncovered_profile_keys(&baseline, &[], &[]).is_empty());
    }
}
