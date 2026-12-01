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

use std::path::PathBuf;

use clap::{ArgGroup, Args, Parser};

use crate::cfg::dispatch::Dispatch;
use crate::uefi_settings::{Setting, parse_setting};

#[derive(Dispatch, Parser, Debug)]
pub(crate) enum Cmd {
    #[clap(about = "List the stored UEFI settings profiles")]
    List(List),
    #[clap(about = "Show one UEFI settings profile")]
    Get(Get),
    #[clap(about = "Store a UEFI settings profile")]
    Create(Create),
    #[clap(about = "Replace the hardware classes and settings of a UEFI settings profile")]
    Update(Update),
    #[clap(about = "Remove a UEFI settings profile")]
    Delete(Delete),
}

#[derive(Args, Debug)]
#[clap(group(
    ArgGroup::new("settings")
        .required(true)
        .args(["set", "file"]),
))]
pub(crate) struct Settings {
    #[clap(
        long,
        value_name = "NAME=VALUE",
        value_parser = parse_setting,
        help = "One common setting of the profile: numa_zones_per_socket=<zones> or \
                grace_egm=<true|false>. Repeatable. true and false are sent as booleans, an \
                integer as a number, anything else as a string. Exactly one of --set and \
                --file is required"
    )]
    pub(super) set: Vec<Setting>,
    #[clap(
        long,
        value_name = "PATH",
        help = "JSON file holding one object of common setting name to value. Exactly one of \
                --set and --file is required"
    )]
    pub(super) file: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub(crate) struct HardwareClasses {
    #[clap(
        long = "hardware-class",
        value_name = "HARDWARE_CLASS",
        required = true,
        help = "A hardware class the profile supports. Repeatable. Each must be a class \
                exploration records, with a baseline that sets every attribute the profile \
                changes"
    )]
    pub(super) hardware_classes: Vec<String>,
}

#[derive(Parser, Debug)]
#[command(after_long_help = "\
EXAMPLES:

List every profile:
    $ nico-admin-cli uefi-settings profile list

List the profiles SR680a V3 servers support:
    $ nico-admin-cli uefi-settings profile list --hardware-class lenovo_thinksystem-sr680a-v3

")]
pub(crate) struct List {
    #[clap(long, help = "List only the profiles supporting this hardware class")]
    pub(super) hardware_class: Option<String>,
}

#[derive(Parser, Debug)]
#[command(after_long_help = "\
EXAMPLES:

Show a profile:
    $ nico-admin-cli uefi-settings profile get numa-2-zones

")]
pub(crate) struct Get {
    #[clap(help = "Name of the profile")]
    pub(super) name: String,
}

#[derive(Parser, Debug)]
#[command(after_long_help = "\
EXAMPLES:

Store a profile that splits each socket into two NUMA zones:
    $ nico-admin-cli uefi-settings profile create numa-2-zones \
    --hardware-class lenovo_thinksystem-sr680a-v3 --set numa_zones_per_socket=2

Store a profile that turns Grace EGM off, from a JSON file:
    $ nico-admin-cli uefi-settings profile create egm-off \
    --hardware-class nvidia_gb200-nvl --file ./egm-off.json

")]
pub(crate) struct Create {
    #[clap(help = "Name of the profile: lowercase letters, digits and '-'")]
    pub(super) name: String,
    #[clap(flatten)]
    pub(super) hardware_classes: HardwareClasses,
    #[clap(flatten)]
    pub(super) settings: Settings,
}

#[derive(Parser, Debug)]
#[command(after_long_help = "\
EXAMPLES:

Replace the classes and settings of a profile:
    $ nico-admin-cli uefi-settings profile update numa-2-zones \
    --hardware-class lenovo_thinksystem-sr680a-v3 --hardware-class dell-inc_poweredge-r750 \
    --set numa_zones_per_socket=2

Replace them, failing if someone else wrote first:
    $ nico-admin-cli uefi-settings profile update numa-2-zones \
    --hardware-class lenovo_thinksystem-sr680a-v3 --set numa_zones_per_socket=2 \
    --if-version-match V7-T1789080000000000

")]
pub(crate) struct Update {
    #[clap(help = "Name of the profile")]
    pub(super) name: String,
    #[clap(flatten)]
    pub(super) hardware_classes: HardwareClasses,
    #[clap(flatten)]
    pub(super) settings: Settings,
    #[clap(
        long,
        help = "Apply only if the stored version still matches this. Omitted \
                applies to whatever is stored now"
    )]
    pub(super) if_version_match: Option<String>,
}

#[derive(Parser, Debug)]
#[command(after_long_help = "\
EXAMPLES:

Remove a profile:
    $ nico-admin-cli uefi-settings profile delete numa-2-zones

Remove a profile, failing if someone else wrote first:
    $ nico-admin-cli uefi-settings profile delete numa-2-zones \
    --if-version-match V7-T1789080000000000

")]
pub(crate) struct Delete {
    #[clap(help = "Name of the profile")]
    pub(super) name: String,
    #[clap(
        long,
        help = "Apply only if the stored version still matches this. Omitted \
                applies to whatever is stored now"
    )]
    pub(super) if_version_match: Option<String>,
}
