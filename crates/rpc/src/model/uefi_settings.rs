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
use std::collections::{BTreeMap, HashMap};

use config_version::ConfigVersion;
use model::instance::uefi_settings::{InstanceUefiSettingsPhase, InstanceUefiSettingsReport};
use model::uefi_settings::{
    CommonUefiSettings, DeleteUefiSettingsBaseline, DeleteUefiSettingsProfile,
    NewUefiSettingsBaseline, NewUefiSettingsProfile, UefiSettingsBaseline, UefiSettingsDocument,
    UefiSettingsProfile, UpdateUefiSettingsBaseline, UpdateUefiSettingsProfile,
    validate_baseline_hardware_class, validate_profile_hardware_classes, validate_profile_name,
};
use prost_types::value::Kind;
use serde_json::{Number, Value};

use crate as rpc;
use crate::errors::RpcDataConversionError;

const MAX_EXACT_INTEGER: f64 = 9_007_199_254_740_992.0;

/// The JSON form of the UEFI setting `name`, which must be a string, a
/// boolean or an integer.
pub fn json_value(name: &str, value: prost_types::Value) -> Result<Value, RpcDataConversionError> {
    let invalid = |kind: &str| {
        RpcDataConversionError::InvalidValue(
            kind.to_string(),
            format!("UEFI setting {name} must be a string, a boolean or an integer"),
        )
    };
    match value.kind.ok_or_else(|| invalid("an unset value"))? {
        Kind::StringValue(text) => Ok(Value::String(text)),
        Kind::BoolValue(flag) => Ok(Value::Bool(flag)),
        Kind::NumberValue(number) if number.fract() == 0.0 && number.abs() < MAX_EXACT_INTEGER => {
            Ok(Value::Number(Number::from(number as i64)))
        }
        Kind::NumberValue(number) => Err(invalid(&number.to_string())),
        Kind::NullValue(_) => Err(invalid("null")),
        Kind::StructValue(_) => Err(invalid("a struct")),
        Kind::ListValue(_) => Err(invalid("a list")),
    }
}

/// The protobuf form of a stored UEFI setting value.
pub fn proto_value(value: &Value) -> prost_types::Value {
    let kind = match value {
        Value::String(text) => Kind::StringValue(text.clone()),
        Value::Bool(flag) => Kind::BoolValue(*flag),
        Value::Number(number) => Kind::NumberValue(number.as_f64().unwrap_or_default()),
        other => Kind::StringValue(other.to_string()),
    };
    prost_types::Value { kind: Some(kind) }
}

fn json_settings(
    settings: HashMap<String, prost_types::Value>,
) -> Result<BTreeMap<String, Value>, RpcDataConversionError> {
    settings
        .into_iter()
        .map(|(name, value)| {
            let value = json_value(&name, value)?;
            Ok((name, value))
        })
        .collect()
}

fn proto_settings(settings: &BTreeMap<String, Value>) -> HashMap<String, prost_types::Value> {
    settings
        .iter()
        .map(|(name, value)| (name.clone(), proto_value(value)))
        .collect()
}

fn parse_settings(
    settings: HashMap<String, prost_types::Value>,
) -> Result<UefiSettingsDocument, RpcDataConversionError> {
    let document = UefiSettingsDocument {
        attributes: json_settings(settings)?,
    };
    document
        .validate()
        .map_err(|error| RpcDataConversionError::InvalidArgument(error.to_string()))?;
    Ok(document)
}

fn parse_common_settings(
    settings: HashMap<String, prost_types::Value>,
) -> Result<CommonUefiSettings, RpcDataConversionError> {
    let settings = CommonUefiSettings {
        settings: json_settings(settings)?,
    };
    settings
        .validate()
        .map_err(|error| RpcDataConversionError::InvalidArgument(error.to_string()))?;
    Ok(settings)
}

fn parse_profile_name(value: String) -> Result<String, RpcDataConversionError> {
    validate_profile_name(&value)
        .map_err(|error| RpcDataConversionError::InvalidArgument(error.to_string()))?;
    Ok(value)
}

fn parse_hardware_classes(mut value: Vec<String>) -> Result<Vec<String>, RpcDataConversionError> {
    validate_profile_hardware_classes(&value)
        .map_err(|error| RpcDataConversionError::InvalidArgument(error.to_string()))?;
    value.sort();
    Ok(value)
}

fn parse_hardware_class(value: String) -> Result<String, RpcDataConversionError> {
    validate_baseline_hardware_class(&value)
        .map_err(|error| RpcDataConversionError::InvalidArgument(error.to_string()))?;
    Ok(value)
}

fn parse_if_version_match(
    value: Option<String>,
) -> Result<Option<ConfigVersion>, RpcDataConversionError> {
    value
        .map(|version| {
            version
                .parse()
                .map_err(|_| RpcDataConversionError::InvalidConfigVersion(version))
        })
        .transpose()
}

impl From<UefiSettingsBaseline> for rpc::forge::UefiSettingsBaseline {
    fn from(value: UefiSettingsBaseline) -> Self {
        Self {
            hardware_class: value.hardware_class,
            version: value.version.to_string(),
            settings: proto_settings(&value.settings.attributes),
            updated_at: Some(value.updated_at.into()),
            updated_by: value.updated_by,
        }
    }
}

impl From<UefiSettingsProfile> for rpc::forge::UefiSettingsProfile {
    fn from(value: UefiSettingsProfile) -> Self {
        Self {
            name: value.name,
            version: value.version.to_string(),
            hardware_classes: value.hardware_classes,
            settings: proto_settings(&value.settings.settings),
            updated_at: Some(value.updated_at.into()),
            updated_by: value.updated_by,
        }
    }
}

impl From<InstanceUefiSettingsPhase> for rpc::forge::InstanceUefiSettingsPhase {
    fn from(value: InstanceUefiSettingsPhase) -> Self {
        match value {
            InstanceUefiSettingsPhase::Pending => Self::Pending,
            InstanceUefiSettingsPhase::Applying => Self::Applying,
            InstanceUefiSettingsPhase::Applied => Self::Applied,
            InstanceUefiSettingsPhase::Failed => Self::Failed,
        }
    }
}

impl From<InstanceUefiSettingsReport> for rpc::forge::InstanceUefiSettingsStatus {
    fn from(value: InstanceUefiSettingsReport) -> Self {
        let InstanceUefiSettingsReport { settings, status } = value;
        Self {
            profile: settings.profile,
            profile_version: settings.profile_version.to_string(),
            hardware_class: settings.hardware_class,
            baseline_version: settings.baseline_version.to_string(),
            phase: rpc::forge::InstanceUefiSettingsPhase::from(status.phase).into(),
            drift: status
                .drift
                .into_iter()
                .map(|drift| rpc::forge::InstanceUefiSettingDrift {
                    attribute: drift.attribute,
                    expected: drift.expected.to_string(),
                    actual: drift.actual.map(|actual| actual.to_string()),
                })
                .collect(),
            observed_at: status.observed_at.map(Into::into),
            failure: status.failure,
        }
    }
}

impl TryFrom<rpc::forge::CreateUefiSettingsProfileRequest> for NewUefiSettingsProfile {
    type Error = RpcDataConversionError;

    fn try_from(value: rpc::forge::CreateUefiSettingsProfileRequest) -> Result<Self, Self::Error> {
        Ok(Self {
            name: parse_profile_name(value.name)?,
            hardware_classes: parse_hardware_classes(value.hardware_classes)?,
            settings: parse_common_settings(value.settings)?,
        })
    }
}

impl TryFrom<rpc::forge::UpdateUefiSettingsProfileRequest> for UpdateUefiSettingsProfile {
    type Error = RpcDataConversionError;

    fn try_from(value: rpc::forge::UpdateUefiSettingsProfileRequest) -> Result<Self, Self::Error> {
        Ok(Self {
            name: parse_profile_name(value.name)?,
            hardware_classes: parse_hardware_classes(value.hardware_classes)?,
            settings: parse_common_settings(value.settings)?,
            if_version_match: parse_if_version_match(value.if_version_match)?,
        })
    }
}

impl TryFrom<rpc::forge::DeleteUefiSettingsProfileRequest> for DeleteUefiSettingsProfile {
    type Error = RpcDataConversionError;

    fn try_from(value: rpc::forge::DeleteUefiSettingsProfileRequest) -> Result<Self, Self::Error> {
        Ok(Self {
            name: value.name,
            if_version_match: parse_if_version_match(value.if_version_match)?,
        })
    }
}

impl TryFrom<rpc::forge::CreateUefiSettingsBaselineRequest> for NewUefiSettingsBaseline {
    type Error = RpcDataConversionError;

    fn try_from(value: rpc::forge::CreateUefiSettingsBaselineRequest) -> Result<Self, Self::Error> {
        Ok(Self {
            hardware_class: parse_hardware_class(value.hardware_class)?,
            settings: parse_settings(value.settings)?,
        })
    }
}

impl TryFrom<rpc::forge::UpdateUefiSettingsBaselineRequest> for UpdateUefiSettingsBaseline {
    type Error = RpcDataConversionError;

    fn try_from(value: rpc::forge::UpdateUefiSettingsBaselineRequest) -> Result<Self, Self::Error> {
        Ok(Self {
            hardware_class: parse_hardware_class(value.hardware_class)?,
            settings: parse_settings(value.settings)?,
            if_version_match: parse_if_version_match(value.if_version_match)?,
        })
    }
}

impl TryFrom<rpc::forge::DeleteUefiSettingsBaselineRequest> for DeleteUefiSettingsBaseline {
    type Error = RpcDataConversionError;

    fn try_from(value: rpc::forge::DeleteUefiSettingsBaselineRequest) -> Result<Self, Self::Error> {
        Ok(Self {
            hardware_class: value.hardware_class,
            if_version_match: parse_if_version_match(value.if_version_match)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use prost_types::{ListValue, Struct};
    use serde_json::json;

    use super::*;

    fn value(kind: Kind) -> prost_types::Value {
        prost_types::Value { kind: Some(kind) }
    }

    #[test]
    fn an_instance_reports_its_profile_version_and_drift_per_setting() {
        use model::instance::uefi_settings::{
            InstanceUefiSettings, InstanceUefiSettingsStatus, UefiSettingDrift,
        };

        let version = ConfigVersion::initial();
        let report = InstanceUefiSettingsReport {
            settings: InstanceUefiSettings {
                hardware_class: "lenovo_thinksystem-sr670".to_string(),
                baseline_version: version,
                baseline: UefiSettingsDocument {
                    attributes: BTreeMap::from([("Processors_SNC".to_string(), json!("Disabled"))]),
                },
                profile: "numa-2-zones".to_string(),
                profile_version: version,
                profile_settings: CommonUefiSettings {
                    settings: BTreeMap::from([("numa_zones_per_socket".to_string(), json!(2))]),
                },
                attributes: BTreeMap::from([("Processors_SNC".to_string(), json!("SNC2"))]),
            },
            status: InstanceUefiSettingsStatus {
                phase: InstanceUefiSettingsPhase::Applied,
                drift: vec![
                    UefiSettingDrift {
                        attribute: "Processors_SNC".to_string(),
                        expected: json!("SNC2"),
                        actual: Some(json!("Disabled")),
                    },
                    UefiSettingDrift {
                        attribute: "Missing".to_string(),
                        expected: json!(true),
                        actual: None,
                    },
                ],
                observed_at: None,
                failure: None,
            },
        };
        let status = rpc::forge::InstanceUefiSettingsStatus::from(report);
        assert_eq!(status.profile, "numa-2-zones");
        assert_eq!(status.profile_version, version.to_string());
        assert_eq!(status.baseline_version, version.to_string());
        assert_eq!(
            status.phase(),
            rpc::forge::InstanceUefiSettingsPhase::Applied
        );
        assert_eq!(
            status.drift,
            vec![
                rpc::forge::InstanceUefiSettingDrift {
                    attribute: "Processors_SNC".to_string(),
                    expected: r#""SNC2""#.to_string(),
                    actual: Some(r#""Disabled""#.to_string()),
                },
                rpc::forge::InstanceUefiSettingDrift {
                    attribute: "Missing".to_string(),
                    expected: "true".to_string(),
                    actual: None,
                },
            ]
        );
    }

    #[test]
    fn settings_round_trip_as_strings_booleans_and_integers() {
        for setting in [json!("NPS4"), json!(true), json!(48), json!(-2)] {
            assert_eq!(
                json_value("Setting", proto_value(&setting)).unwrap(),
                setting
            );
        }
    }

    #[test]
    fn other_values_are_refused() {
        for refused in [
            prost_types::Value { kind: None },
            value(Kind::NullValue(0)),
            value(Kind::NumberValue(1.5)),
            value(Kind::NumberValue(MAX_EXACT_INTEGER)),
            value(Kind::ListValue(ListValue { values: vec![] })),
            value(Kind::StructValue(Struct::default())),
        ] {
            assert!(
                json_value("Setting", refused.clone()).is_err(),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn requests_become_validated_baselines() {
        let request = rpc::forge::UpdateUefiSettingsBaselineRequest {
            hardware_class: "lenovo_thinksystem-sr675-v3".to_string(),
            settings: HashMap::from([
                (
                    "Memory_NUMANodesPerSocket".to_string(),
                    value(Kind::StringValue("NPS4".to_string())),
                ),
                ("Processors_SMT".to_string(), value(Kind::BoolValue(false))),
            ]),
            if_version_match: Some(ConfigVersion::initial().to_string()),
        };
        let update = UpdateUefiSettingsBaseline::try_from(request).unwrap();
        assert_eq!(
            update.settings.attributes,
            BTreeMap::from([
                ("Memory_NUMANodesPerSocket".to_string(), json!("NPS4")),
                ("Processors_SMT".to_string(), json!(false)),
            ])
        );
        assert_eq!(
            update.if_version_match.map(|version| version.version_nr()),
            Some(ConfigVersion::initial().version_nr())
        );
    }

    #[test]
    fn requests_with_a_bad_class_settings_or_version_are_refused() {
        let numa = HashMap::from([(
            "Memory_NUMANodesPerSocket".to_string(),
            value(Kind::StringValue("NPS4".to_string())),
        )]);
        for (hardware_class, settings) in [
            ("any", numa.clone()),
            ("unknown_nomodel", numa.clone()),
            ("Not A Class", numa),
            ("lenovo_thinksystem-sr675-v3", HashMap::new()),
            (
                "lenovo_thinksystem-sr675-v3",
                HashMap::from([("Half".to_string(), value(Kind::NumberValue(0.5)))]),
            ),
        ] {
            let request = rpc::forge::CreateUefiSettingsBaselineRequest {
                hardware_class: hardware_class.to_string(),
                settings,
            };
            assert!(
                NewUefiSettingsBaseline::try_from(request).is_err(),
                "{hardware_class}"
            );
        }
        let delete = rpc::forge::DeleteUefiSettingsBaselineRequest {
            hardware_class: "lenovo_thinksystem-sr675-v3".to_string(),
            if_version_match: Some("not-a-version".to_string()),
        };
        assert!(DeleteUefiSettingsBaseline::try_from(delete).is_err());
    }

    fn numa_zones(zones: f64) -> HashMap<String, prost_types::Value> {
        HashMap::from([(
            "numa_zones_per_socket".to_string(),
            value(Kind::NumberValue(zones)),
        )])
    }

    #[test]
    fn profile_requests_become_validated_profiles_with_sorted_classes() {
        let request = rpc::forge::UpdateUefiSettingsProfileRequest {
            name: "numa-4-zones".to_string(),
            hardware_classes: vec![
                "lenovo_thinksystem-sr680a-v3".to_string(),
                "dell-inc_poweredge-r750".to_string(),
            ],
            settings: HashMap::from([
                (
                    "numa_zones_per_socket".to_string(),
                    value(Kind::NumberValue(4.0)),
                ),
                ("grace_egm".to_string(), value(Kind::BoolValue(false))),
            ]),
            if_version_match: Some(ConfigVersion::initial().to_string()),
        };
        let update = UpdateUefiSettingsProfile::try_from(request).unwrap();
        assert_eq!(update.name, "numa-4-zones");
        assert_eq!(
            update.hardware_classes,
            ["dell-inc_poweredge-r750", "lenovo_thinksystem-sr680a-v3"]
        );
        assert_eq!(
            update.settings.settings,
            BTreeMap::from([
                ("grace_egm".to_string(), json!(false)),
                ("numa_zones_per_socket".to_string(), json!(4)),
            ])
        );
        assert_eq!(
            update.if_version_match.map(|version| version.version_nr()),
            Some(ConfigVersion::initial().version_nr())
        );
    }

    #[test]
    fn profile_requests_with_a_bad_name_class_settings_or_version_are_refused() {
        let class = || vec!["lenovo_thinksystem-sr680a-v3".to_string()];
        for (name, hardware_classes, settings) in [
            ("Numa 4", class(), numa_zones(4.0)),
            ("", class(), numa_zones(4.0)),
            ("numa-4", vec![], numa_zones(4.0)),
            ("numa-4", vec!["any".to_string()], numa_zones(4.0)),
            (
                "numa-4",
                vec!["unknown_nomodel".to_string()],
                numa_zones(4.0),
            ),
            ("numa-4", [class(), class()].concat(), numa_zones(4.0)),
            ("numa-4", class(), HashMap::new()),
            ("numa-4", class(), numa_zones(0.5)),
        ] {
            let request = rpc::forge::CreateUefiSettingsProfileRequest {
                name: name.to_string(),
                hardware_classes: hardware_classes.clone(),
                settings,
            };
            assert!(
                NewUefiSettingsProfile::try_from(request).is_err(),
                "{name} {hardware_classes:?}"
            );
        }
        let delete = rpc::forge::DeleteUefiSettingsProfileRequest {
            name: "numa-4".to_string(),
            if_version_match: Some("not-a-version".to_string()),
        };
        assert!(DeleteUefiSettingsProfile::try_from(delete).is_err());
    }

    #[test]
    fn a_stored_profile_reports_its_common_settings() {
        let version = ConfigVersion::initial();
        let profile = UefiSettingsProfile {
            name: "egm-off".to_string(),
            version,
            hardware_classes: vec!["nvidia_gb200-nvl".to_string()],
            settings: CommonUefiSettings {
                settings: BTreeMap::from([("grace_egm".to_string(), json!(false))]),
            },
            updated_at: chrono::DateTime::UNIX_EPOCH,
            updated_by: "operator".to_string(),
        };
        let reported = rpc::forge::UefiSettingsProfile::from(profile);
        assert_eq!(reported.name, "egm-off");
        assert_eq!(reported.version, version.to_string());
        assert_eq!(reported.hardware_classes, ["nvidia_gb200-nvl"]);
        assert_eq!(
            reported.settings,
            HashMap::from([("grace_egm".to_string(), value(Kind::BoolValue(false)))])
        );
        assert_eq!(reported.updated_by, "operator");
    }
}
