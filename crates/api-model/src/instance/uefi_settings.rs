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

use chrono::{DateTime, Utc};
use config_version::ConfigVersion;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::uefi_settings::{CommonUefiSettings, UefiSettingsDocument};

/// The UEFI settings an instance holds from allocation until its release
/// completes: its hardware class's baseline and the profile version it was
/// created with, resolved to the attributes of its host's BIOS driver.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct InstanceUefiSettings {
    pub hardware_class: String,
    pub baseline_version: ConfigVersion,
    pub baseline: UefiSettingsDocument,
    pub profile: String,
    pub profile_version: ConfigVersion,
    pub profile_settings: CommonUefiSettings,
    /// The profile's settings as the BIOS driver writes them, by attribute.
    pub attributes: BTreeMap<String, Value>,
}

impl InstanceUefiSettings {
    /// The settings the instance's host should have: the baseline, with the
    /// profile's attributes over it.
    pub fn expected(&self) -> BTreeMap<String, Value> {
        let mut expected = self.baseline.attributes.clone();
        expected.extend(
            self.attributes
                .iter()
                .map(|(name, value)| (name.clone(), value.clone())),
        );
        expected
    }

    /// The attributes the profile writes.
    pub fn profile_keys(&self) -> BTreeSet<String> {
        self.attributes.keys().cloned().collect()
    }
}

/// How far NICo got writing an instance's UEFI settings profile before
/// handover.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstanceUefiSettingsPhase {
    /// NICo has not checked the host yet.
    #[default]
    Pending,
    /// NICo is writing the profile during its own reboots.
    Applying,
    /// The host had the profile before the tenant's first boot.
    Applied,
    /// NICo could not write the profile, and the instance failed.
    Failed,
}

/// One UEFI setting whose reported value differs from the instance's.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct UefiSettingDrift {
    pub attribute: String,
    pub expected: Value,
    /// `None` when the BMC does not report the attribute.
    pub actual: Option<Value>,
}

/// What NICo last did with, and observed of, an instance's UEFI settings.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct InstanceUefiSettingsStatus {
    #[serde(default)]
    pub phase: InstanceUefiSettingsPhase,
    #[serde(default)]
    pub drift: Vec<UefiSettingDrift>,
    #[serde(default)]
    pub observed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub failure: Option<String>,
}

/// An instance's UEFI settings and their status, as its status reports them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstanceUefiSettingsReport {
    pub settings: InstanceUefiSettings,
    pub status: InstanceUefiSettingsStatus,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn held() -> InstanceUefiSettings {
        InstanceUefiSettings {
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
        }
    }

    #[test]
    fn the_profile_overrides_the_baseline_it_was_allocated_with() {
        let held = held();
        assert_eq!(
            held.expected(),
            serde_json::from_value::<BTreeMap<String, Value>>(
                json!({"Processors_SNC": "SNC2", "Power_CStates": 2})
            )
            .unwrap()
        );
        assert_eq!(
            held.profile_keys(),
            BTreeSet::from(["Processors_SNC".to_string()])
        );
    }

    #[test]
    fn held_settings_and_status_round_trip_through_json() {
        let held = held();
        let stored = serde_json::to_value(&held).unwrap();
        assert_eq!(
            serde_json::from_value::<InstanceUefiSettings>(stored).unwrap(),
            held
        );

        let status: InstanceUefiSettingsStatus = serde_json::from_value(json!({})).unwrap();
        assert_eq!(status, InstanceUefiSettingsStatus::default());
        assert_eq!(status.phase, InstanceUefiSettingsPhase::Pending);
        assert_eq!(
            serde_json::to_value(InstanceUefiSettingsPhase::Applying).unwrap(),
            json!("applying")
        );
    }
}
