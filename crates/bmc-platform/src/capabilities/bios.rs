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

use std::collections::BTreeMap;
use std::fmt;

use async_trait::async_trait;
use nv_redfish::core::Bmc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{BootInterfaceSelector, DriverOutcome, OpCx, PlatformError};

/// BIOS attribute names and values.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct BiosSettings {
    /// BIOS attribute values by attribute name; nulls are omitted.
    pub attributes: BTreeMap<String, Value>,
}

/// One BIOS attribute whose reported value differs from the expectation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BiosDiff {
    /// Attribute name.
    pub key: String,
    /// Value NICo wants.
    pub expected: Value,
    /// Value the BMC reports; `None` when the BMC does not expose the attribute.
    pub actual: Option<Value>,
}

/// Whether expected BIOS settings are applied, with every difference.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BiosStatus {
    /// True when `differences` is empty.
    pub is_applied: bool,
    /// Expected attributes whose current value differs.
    pub differences: Vec<BiosDiff>,
}

/// Names the BIOS attributes a driver writes itself.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BiosAttributePattern {
    /// Matches the attribute with exactly this name.
    Exact(&'static str),
    /// Matches every attribute whose name starts with this text.
    Prefix(&'static str),
    /// Matches every attribute whose name contains this text.
    Contains(&'static str),
}

impl BiosAttributePattern {
    pub fn matches(&self, name: &str) -> bool {
        match self {
            Self::Exact(pattern) => name == *pattern,
            Self::Prefix(pattern) => name.starts_with(pattern),
            Self::Contains(pattern) => name.contains(pattern),
        }
    }
}

/// Writes the name, with `*` for the text a prefix or contains pattern leaves open.
impl fmt::Display for BiosAttributePattern {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exact(name) => write!(formatter, "{name}"),
            Self::Prefix(prefix) => write!(formatter, "{prefix}*"),
            Self::Contains(text) => write!(formatter, "*{text}*"),
        }
    }
}

/// A UEFI setting profiles name the same way on every platform. Each BIOS
/// driver maps it to its own attribute and values.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum CommonBiosSetting {
    /// Memory NUMA zones per CPU socket, a whole number: NPS on AMD, SNC on Intel.
    NumaZonesPerSocket,
    /// Grace extended GPU memory (EGM) on GB200 and GB300, true or false.
    GraceEgm,
}

impl CommonBiosSetting {
    /// Every common setting.
    pub const ALL: [Self; 2] = [Self::NumaZonesPerSocket, Self::GraceEgm];

    /// The name profiles use for this setting.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NumaZonesPerSocket => "numa_zones_per_socket",
            Self::GraceEgm => "grace_egm",
        }
    }

    /// The common setting profiles call `name`, if any.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|setting| setting.as_str() == name)
    }

    /// Whether `value` has the type this setting takes.
    pub fn takes(self, value: &Value) -> bool {
        match self {
            Self::NumaZonesPerSocket => value.as_i64().is_some_and(|zones| zones > 0),
            Self::GraceEgm => value.is_boolean(),
        }
    }

    /// The values this setting takes, as error messages name them.
    pub const fn value_description(self) -> &'static str {
        match self {
            Self::NumaZonesPerSocket => "a whole number of NUMA zones per socket",
            Self::GraceEgm => "true or false",
        }
    }
}

impl fmt::Display for CommonBiosSetting {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A value in a driver's mapping table.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BiosValue {
    /// A string, such as an enumeration member.
    Text(&'static str),
    /// A boolean.
    Bool(bool),
    /// An integer, which also matches a numeric string.
    Integer(i64),
}

impl BiosValue {
    /// Whether `value` holds this value.
    pub fn matches(self, value: &Value) -> bool {
        match self {
            Self::Text(expected) => value.as_str() == Some(expected),
            Self::Bool(expected) => value.as_bool() == Some(expected),
            Self::Integer(expected) => {
                value.as_i64().or_else(|| value.as_str()?.parse().ok()) == Some(expected)
            }
        }
    }
}

impl From<BiosValue> for Value {
    fn from(value: BiosValue) -> Self {
        match value {
            BiosValue::Text(text) => Value::from(text),
            BiosValue::Bool(flag) => Value::from(flag),
            BiosValue::Integer(number) => Value::from(number),
        }
    }
}

/// Writes the value as JSON, so a string is quoted.
impl fmt::Display for BiosValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", Value::from(*self))
    }
}

/// How a BIOS driver writes one common setting: the attribute it sets and the
/// attribute value for each common value it supports.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BiosSettingMapping {
    /// The common setting.
    pub setting: CommonBiosSetting,
    /// The attribute the driver writes; a prefix or contains pattern where the
    /// BIOS adds a suffix to the name.
    pub attribute: BiosAttributePattern,
    /// Each common value the driver supports, with the attribute value it writes.
    pub values: &'static [(BiosValue, BiosValue)],
}

impl BiosSettingMapping {
    /// The attribute value for the common `value`; `None` when the driver
    /// does not map that value.
    pub fn attribute_value(&self, value: &Value) -> Option<BiosValue> {
        self.values
            .iter()
            .find(|(common, _)| common.matches(value))
            .map(|(_, attribute)| *attribute)
    }

    /// The common values the driver maps, in table order.
    pub fn common_values(&self) -> impl Iterator<Item = BiosValue> + '_ {
        self.values.iter().map(|(common, _)| *common)
    }
}

/// The BIOS attributes drivers write themselves, which a profile never overrides.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FixedBiosSettings {
    pub patterns: Vec<BiosAttributePattern>,
}

impl FixedBiosSettings {
    pub fn new(patterns: impl IntoIterator<Item = BiosAttributePattern>) -> Self {
        Self {
            patterns: patterns.into_iter().collect(),
        }
    }

    /// Whether any pattern matches the attribute `name`.
    pub fn covers(&self, name: &str) -> bool {
        self.patterns.iter().any(|pattern| pattern.matches(name))
    }

    /// Adds the patterns of `other` not already listed.
    pub fn extend(&mut self, other: Self) {
        for pattern in other.patterns {
            if !self.patterns.contains(&pattern) {
                self.patterns.push(pattern);
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    pub fn covered_keys<'a, V>(&self, settings: &'a BTreeMap<String, V>) -> Vec<&'a str> {
        settings
            .keys()
            .map(String::as_str)
            .filter(|name| self.covers(name))
            .collect()
    }
}

/// BIOS setup for machine provisioning.
///
/// Each driver knows the BIOS settings its platform needs; callers pass only
/// their own profile for the model, which never overrides them. Every operation
/// defaults to delegating to [`Self::standard`], except
/// [`Self::clear_uefi_password`], which goes through the driver's own
/// [`Self::change_uefi_password`]; a driver implements only the operations its
/// platform deviates on.
#[async_trait]
pub trait Bios<B: Bmc>: Send + Sync {
    /// The driver every operation this driver does not implement delegates to.
    ///
    /// Vendor and model drivers return the capability's standard driver and
    /// implement only their deviations. The standard driver implements every
    /// operation and returns `self`.
    fn standard(&self) -> &dyn Bios<B>;

    /// The BIOS attributes this driver writes itself; the default is empty.
    fn fixed_settings(&self) -> FixedBiosSettings {
        FixedBiosSettings::default()
    }

    /// The common settings this driver maps to its own attributes, at most one
    /// mapping per setting; the default maps none.
    fn setting_mappings(&self) -> &'static [BiosSettingMapping] {
        &[]
    }

    /// Stages the platform's BIOS settings and `profile` for the next reset,
    /// including infinite boot on platforms that have the setting and a TPM
    /// clear on platforms whose setup clears the TPM. The BIOS performs a TPM
    /// clear on the next boot and resets the request, so [`Self::status`] does
    /// not compare it.
    ///
    /// `boot_interface` is the host interface boot order setup will put first,
    /// or `None` on a host without one; platforms whose boot order reads BIOS
    /// settings stage them here so the reset that applies them precedes boot
    /// order setup.
    async fn apply(
        &self,
        cx: &OpCx<'_, B>,
        profile: &BiosSettings,
        boot_interface: Option<&BootInterfaceSelector>,
    ) -> Result<DriverOutcome, PlatformError> {
        self.standard().apply(cx, profile, boot_interface).await
    }

    /// Whether the platform's BIOS settings and `profile` are in effect for
    /// `boot_interface`, with every difference.
    async fn status(
        &self,
        cx: &OpCx<'_, B>,
        profile: &BiosSettings,
        boot_interface: Option<&BootInterfaceSelector>,
    ) -> Result<BiosStatus, PlatformError> {
        self.standard().status(cx, profile, boot_interface).await
    }

    /// Restores the BIOS defaults.
    async fn reset(&self, cx: &OpCx<'_, B>) -> Result<DriverOutcome, PlatformError> {
        self.standard().reset(cx).await
    }

    /// Discards settings staged for the next reset.
    async fn clear_pending(&self, cx: &OpCx<'_, B>) -> Result<DriverOutcome, PlatformError> {
        self.standard().clear_pending(cx).await
    }

    /// Changes the UEFI administrator password; the driver knows the BIOS's password slot.
    async fn change_uefi_password(
        &self,
        cx: &OpCx<'_, B>,
        current_password: &str,
        new_password: &str,
    ) -> Result<DriverOutcome, PlatformError> {
        self.standard()
            .change_uefi_password(cx, current_password, new_password)
            .await
    }

    /// Clears the UEFI administrator password by changing it to an empty one.
    async fn clear_uefi_password(
        &self,
        cx: &OpCx<'_, B>,
        current_password: &str,
    ) -> Result<DriverOutcome, PlatformError> {
        self.change_uefi_password(cx, current_password, "").await
    }

    /// Requests that the BIOS clear the TPM on the next boot.
    async fn clear_tpm(&self, cx: &OpCx<'_, B>) -> Result<DriverOutcome, PlatformError> {
        self.standard().clear_tpm(cx).await
    }

    /// Requests that the BIOS reset its NVRAM, which takes effect on the next
    /// boot.
    async fn clear_nvram(&self, cx: &OpCx<'_, B>) -> Result<DriverOutcome, PlatformError> {
        self.standard().clear_nvram(cx).await
    }

    /// Whether the BIOS retries booting indefinitely; `None` when the platform
    /// has no such setting or the BIOS does not report it.
    async fn infinite_boot_enabled(&self, cx: &OpCx<'_, B>) -> Result<Option<bool>, PlatformError> {
        self.standard().infinite_boot_enabled(cx).await
    }
}

#[cfg(test)]
mod tests {
    use carbide_test_support::value_scenarios;

    use super::*;

    fn fixed() -> FixedBiosSettings {
        FixedBiosSettings::new([
            BiosAttributePattern::Exact("BootMode"),
            BiosAttributePattern::Prefix("IPv4HTTPSupport"),
            BiosAttributePattern::Contains("DisableOptionROM"),
        ])
    }

    #[test]
    fn covers_matches_each_pattern_kind() {
        value_scenarios!(run = |name: &str| fixed().covers(name);
            "exact" {
                "BootMode" => true,
                "BootModeX" => false,
                "XBootMode" => false,
            }
            "prefix" {
                "IPv4HTTPSupport" => true,
                "IPv4HTTPSupport_009F" => true,
                "Old_IPv4HTTPSupport" => false,
            }
            "contains" {
                "Pcie6DisableOptionROM" => true,
                "Socket0Pcie6DisableOptionROM_1" => true,
                "DisableOptionRO" => false,
            }
            "other" {
                "NumaNodesPerSocket" => false,
                "" => false,
            }
        );
    }

    #[test]
    fn extend_adds_only_new_patterns() {
        let mut settings = fixed();
        settings.extend(FixedBiosSettings::new([
            BiosAttributePattern::Exact("BootMode"),
            BiosAttributePattern::Exact("SerialComm"),
        ]));
        assert_eq!(settings.patterns.len(), 4);
        assert!(settings.covers("SerialComm"));
        assert!(!FixedBiosSettings::default().covers("BootMode"));
        assert!(FixedBiosSettings::default().is_empty());
    }

    #[test]
    fn patterns_display_the_open_text_as_a_star() {
        assert_eq!(BiosAttributePattern::Exact("EGM").to_string(), "EGM");
        assert_eq!(BiosAttributePattern::Prefix("SNC_").to_string(), "SNC_*");
        assert_eq!(
            BiosAttributePattern::Contains("OptionROM").to_string(),
            "*OptionROM*"
        );
    }

    #[test]
    fn common_settings_round_trip_their_names() {
        for setting in CommonBiosSetting::ALL {
            assert_eq!(
                CommonBiosSetting::from_name(setting.as_str()),
                Some(setting)
            );
            assert_eq!(setting.to_string(), setting.as_str());
        }
        assert_eq!(CommonBiosSetting::from_name("NumaZonesPerSocket"), None);
        assert_eq!(CommonBiosSetting::from_name(""), None);
    }

    #[test]
    fn common_settings_take_only_their_own_value_type() {
        value_scenarios!(run = |(setting, value): (CommonBiosSetting, Value)| setting.takes(&value);
            "NUMA zones per socket" {
                (CommonBiosSetting::NumaZonesPerSocket, Value::from(1)) => true,
                (CommonBiosSetting::NumaZonesPerSocket, Value::from(4)) => true,
                (CommonBiosSetting::NumaZonesPerSocket, Value::from(0)) => false,
                (CommonBiosSetting::NumaZonesPerSocket, Value::from(-2)) => false,
                (CommonBiosSetting::NumaZonesPerSocket, Value::from("4")) => false,
                (CommonBiosSetting::NumaZonesPerSocket, Value::from(true)) => false,
            }
            "Grace EGM" {
                (CommonBiosSetting::GraceEgm, Value::from(true)) => true,
                (CommonBiosSetting::GraceEgm, Value::from(false)) => true,
                (CommonBiosSetting::GraceEgm, Value::from("true")) => false,
                (CommonBiosSetting::GraceEgm, Value::from(1)) => false,
            }
        );
    }

    #[test]
    fn values_match_their_own_json_form() {
        value_scenarios!(run = |(expected, actual): (BiosValue, Value)| expected.matches(&actual);
            "text" {
                (BiosValue::Text("SNC2"), Value::from("SNC2")) => true,
                (BiosValue::Text("SNC2"), Value::from("snc2")) => false,
                (BiosValue::Text("1"), Value::from(1)) => false,
            }
            "boolean" {
                (BiosValue::Bool(true), Value::from(true)) => true,
                (BiosValue::Bool(true), Value::from("true")) => false,
            }
            "integer" {
                (BiosValue::Integer(4), Value::from(4)) => true,
                (BiosValue::Integer(4), Value::from("4")) => true,
                (BiosValue::Integer(4), Value::from(2)) => false,
            }
        );
        for value in [
            BiosValue::Text("Disabled"),
            BiosValue::Bool(false),
            BiosValue::Integer(2),
        ] {
            assert!(value.matches(&Value::from(value)), "{value}");
        }
        assert_eq!(BiosValue::Text("2-Way").to_string(), "\"2-Way\"");
    }

    #[test]
    fn a_mapping_names_the_attribute_value_for_each_common_value() {
        let mapping = BiosSettingMapping {
            setting: CommonBiosSetting::NumaZonesPerSocket,
            attribute: BiosAttributePattern::Prefix("SNC_"),
            values: &[
                (BiosValue::Integer(1), BiosValue::Text("Disable")),
                (BiosValue::Integer(2), BiosValue::Text("Enable SNC2")),
            ],
        };
        assert_eq!(
            mapping.attribute_value(&Value::from(2)),
            Some(BiosValue::Text("Enable SNC2"))
        );
        assert_eq!(mapping.attribute_value(&Value::from(4)), None);
        assert_eq!(
            mapping.common_values().collect::<Vec<_>>(),
            [BiosValue::Integer(1), BiosValue::Integer(2)]
        );
    }

    #[test]
    fn covered_keys_names_only_the_fixed_keys_in_order() {
        let settings = BTreeMap::from([
            ("BootMode".to_string(), Value::from("Uefi")),
            ("IPv4HTTPSupport_009F".to_string(), Value::from("Enabled")),
            ("NumaNodesPerSocket".to_string(), Value::from(4)),
            (
                "Socket1Pcie6DisableOptionROM".to_string(),
                Value::from(true),
            ),
        ]);
        assert_eq!(
            fixed().covered_keys(&settings),
            [
                "BootMode",
                "IPv4HTTPSupport_009F",
                "Socket1Pcie6DisableOptionROM"
            ]
        );
        assert!(
            FixedBiosSettings::default()
                .covered_keys(&settings)
                .is_empty()
        );
    }
}
