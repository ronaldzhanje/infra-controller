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

use std::cell::RefCell;

use clap::Parser;
use clap::error::ErrorKind;
use serde_json::json;

use super::*;
use crate::async_write::CapturedOutput;
use crate::cfg::cli_options::{CliCommand, CliOptions};
use crate::uefi_settings::Cmd as UefiSettingsCmd;

const VERSION: &str = "V7-T1789080000000000";
const NAME: &str = "numa-2-zones";
const LENOVO: &str = "lenovo_thinksystem-sr680a-v3";
const DELL: &str = "dell-inc_poweredge-r750";

#[derive(Debug, PartialEq)]
enum Request {
    List(ListUefiSettingsProfilesRequest),
    Get(GetUefiSettingsProfileRequest),
    Create {
        name: String,
        hardware_classes: Vec<String>,
        settings: BTreeMap<String, Value>,
    },
    Update {
        name: String,
        hardware_classes: Vec<String>,
        settings: BTreeMap<String, Value>,
        if_version_match: Option<String>,
    },
    Delete(DeleteUefiSettingsProfileRequest),
}

#[derive(Default)]
struct FakeClient {
    profiles: Vec<UefiSettingsProfile>,
    requests: RefCell<Vec<Request>>,
}

impl FakeClient {
    fn reported(&self) -> UefiSettingsProfile {
        self.profiles.first().cloned().unwrap_or_default()
    }
}

impl ProfileClient for FakeClient {
    async fn list(
        &self,
        request: ListUefiSettingsProfilesRequest,
    ) -> Result<Vec<UefiSettingsProfile>, Status> {
        self.requests.borrow_mut().push(Request::List(request));
        Ok(self.profiles.clone())
    }

    async fn get(
        &self,
        request: GetUefiSettingsProfileRequest,
    ) -> Result<UefiSettingsProfile, Status> {
        self.requests.borrow_mut().push(Request::Get(request));
        Ok(self.reported())
    }

    async fn create(
        &self,
        request: CreateUefiSettingsProfileRequest,
    ) -> Result<UefiSettingsProfile, Status> {
        self.requests.borrow_mut().push(Request::Create {
            name: request.name,
            hardware_classes: request.hardware_classes,
            settings: request
                .settings
                .into_iter()
                .map(|(name, value)| {
                    let value = json_value(&name, value).expect("a sendable value");
                    (name, value)
                })
                .collect(),
        });
        Ok(self.reported())
    }

    async fn update(
        &self,
        request: UpdateUefiSettingsProfileRequest,
    ) -> Result<UefiSettingsProfile, Status> {
        self.requests.borrow_mut().push(Request::Update {
            name: request.name,
            hardware_classes: request.hardware_classes,
            settings: request
                .settings
                .into_iter()
                .map(|(name, value)| {
                    let value = json_value(&name, value).expect("a sendable value");
                    (name, value)
                })
                .collect(),
            if_version_match: request.if_version_match,
        });
        Ok(self.reported())
    }

    async fn delete(&self, request: DeleteUefiSettingsProfileRequest) -> Result<(), Status> {
        self.requests.borrow_mut().push(Request::Delete(request));
        Ok(())
    }
}

fn try_parse(args: &[&str]) -> Result<Cmd, clap::Error> {
    let argv: Vec<_> = ["nico-admin-cli", "uefi-settings", "profile"]
        .into_iter()
        .chain(args.iter().copied())
        .collect();
    let options = CliOptions::try_parse_from(argv)?;
    let Some(CliCommand::UefiSettings(UefiSettingsCmd::Profile(command))) = options.commands else {
        panic!("expected the public uefi-settings profile command path");
    };
    Ok(command)
}

async fn execute(
    args: &[&str],
    client: &FakeClient,
    format: OutputFormat,
) -> (CarbideCliResult<()>, Vec<u8>) {
    let mut captured = CapturedOutput::new();
    let output = captured.writer();
    let result = match try_parse(args).expect("the profile command parses") {
        Cmd::List(args) => args.execute(client, format, output).await,
        Cmd::Get(args) => args.execute(client, format, output).await,
        Cmd::Create(args) => args.execute(client, format, output).await,
        Cmd::Update(args) => args.execute(client, format, output).await,
        Cmd::Delete(args) => args.execute(client).await,
    };
    (result, captured.into_bytes().await)
}

fn rows(output: &[u8]) -> Vec<Vec<String>> {
    String::from_utf8(output.to_vec())
        .expect("the table is text")
        .lines()
        .filter(|line| line.starts_with('|'))
        .map(|line| {
            line.trim_matches('|')
                .split('|')
                .map(|cell| cell.trim().to_string())
                .collect()
        })
        .collect()
}

fn settings(object: Value) -> BTreeMap<String, Value> {
    serde_json::from_value(object).expect("an object")
}

fn classes(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

fn profile(name: &str, hardware_classes: &[&str], object: Value) -> UefiSettingsProfile {
    UefiSettingsProfile {
        name: name.to_string(),
        version: VERSION.to_string(),
        hardware_classes: classes(hardware_classes),
        settings: settings(object)
            .iter()
            .map(|(name, value)| (name.clone(), proto_value(value)))
            .collect(),
        updated_at: Some(Default::default()),
        updated_by: "operator@example.com".to_string(),
    }
}

fn settings_file(contents: &str) -> tempfile::NamedTempFile {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), contents).unwrap();
    file
}

#[tokio::test]
async fn create_sends_every_class_and_typed_settings() {
    let client = FakeClient::default();
    let (result, _) = execute(
        &[
            "create",
            NAME,
            "--hardware-class",
            LENOVO,
            "--hardware-class",
            DELL,
            "--set",
            "numa_zones_per_socket=2",
            "--set",
            "grace_egm=false",
        ],
        &client,
        OutputFormat::AsciiTable,
    )
    .await;
    result.unwrap();

    assert_eq!(
        *client.requests.borrow(),
        [Request::Create {
            name: NAME.to_string(),
            hardware_classes: classes(&[LENOVO, DELL]),
            settings: settings(json!({"numa_zones_per_socket": 2, "grace_egm": false})),
        }]
    );
}

#[tokio::test]
async fn a_file_sends_each_value_with_its_json_type() {
    let file = settings_file(r#"{"numa_zones_per_socket": 4, "grace_egm": true}"#);
    let client = FakeClient::default();
    let (result, _) = execute(
        &[
            "update",
            NAME,
            "--hardware-class",
            LENOVO,
            "--file",
            file.path().to_str().unwrap(),
            "--if-version-match",
            VERSION,
        ],
        &client,
        OutputFormat::AsciiTable,
    )
    .await;
    result.unwrap();

    assert_eq!(
        *client.requests.borrow(),
        [Request::Update {
            name: NAME.to_string(),
            hardware_classes: classes(&[LENOVO]),
            settings: settings(json!({"numa_zones_per_socket": 4, "grace_egm": true})),
            if_version_match: Some(VERSION.to_string()),
        }]
    );
}

#[test]
fn a_profile_needs_a_class_and_exactly_one_of_set_and_file() {
    for command in ["create", "update"] {
        for (args, kind) in [
            (
                vec!["--set", "grace_egm=true"],
                ErrorKind::MissingRequiredArgument,
            ),
            (
                vec!["--hardware-class", LENOVO],
                ErrorKind::MissingRequiredArgument,
            ),
            (
                vec![
                    "--hardware-class",
                    LENOVO,
                    "--set",
                    "grace_egm=true",
                    "--file",
                    "profile.json",
                ],
                ErrorKind::ArgumentConflict,
            ),
            (
                vec!["--hardware-class", LENOVO, "--set", "grace_egm"],
                ErrorKind::ValueValidation,
            ),
        ] {
            let argv: Vec<&str> = [command, NAME]
                .into_iter()
                .chain(args.iter().copied())
                .collect();
            let error = try_parse(&argv).expect_err("refused while parsing");
            assert_eq!(error.kind(), kind, "{argv:?}");
        }
        try_parse(&[
            command,
            NAME,
            "--hardware-class",
            LENOVO,
            "--set",
            "grace_egm=true",
        ])
        .unwrap();
    }
}

#[tokio::test]
async fn profiles_the_server_would_refuse_never_reach_it() {
    let fraction = settings_file(r#"{"numa_zones_per_socket": 1.5}"#);
    let empty = settings_file("{}");
    let mut refused = vec![
        vec![
            "create",
            "Numa 2",
            "--hardware-class",
            LENOVO,
            "--set",
            "grace_egm=true",
        ],
        vec![
            "create",
            NAME,
            "--hardware-class",
            "any",
            "--set",
            "grace_egm=true",
        ],
        vec![
            "create",
            NAME,
            "--hardware-class",
            LENOVO,
            "--hardware-class",
            LENOVO,
            "--set",
            "grace_egm=true",
        ],
        vec![
            "create",
            NAME,
            "--hardware-class",
            LENOVO,
            "--set",
            "grace_egm=true",
            "--set",
            "grace_egm=false",
        ],
        vec!["list", "--hardware-class", "Not A Class"],
    ];
    for file in [&fraction, &empty] {
        refused.push(vec![
            "update",
            NAME,
            "--hardware-class",
            LENOVO,
            "--file",
            file.path().to_str().unwrap(),
        ]);
    }

    for args in refused {
        let client = FakeClient::default();
        let (result, _) = execute(&args, &client, OutputFormat::AsciiTable).await;
        assert!(result.is_err(), "{args:?}");
        assert!(client.requests.borrow().is_empty(), "{args:?}");
    }
}

#[tokio::test]
async fn list_filters_by_class_and_delete_sends_the_version_to_match() {
    for (args, request) in [
        (
            &["list"][..],
            Request::List(ListUefiSettingsProfilesRequest {
                hardware_class: None,
            }),
        ),
        (
            &["list", "--hardware-class", LENOVO][..],
            Request::List(ListUefiSettingsProfilesRequest {
                hardware_class: Some(LENOVO.to_string()),
            }),
        ),
        (
            &["get", NAME][..],
            Request::Get(GetUefiSettingsProfileRequest {
                name: NAME.to_string(),
            }),
        ),
        (
            &["delete", NAME, "--if-version-match", VERSION][..],
            Request::Delete(DeleteUefiSettingsProfileRequest {
                name: NAME.to_string(),
                if_version_match: Some(VERSION.to_string()),
            }),
        ),
        (
            &["delete", NAME][..],
            Request::Delete(DeleteUefiSettingsProfileRequest {
                name: NAME.to_string(),
                if_version_match: None,
            }),
        ),
    ] {
        let client = FakeClient::default();
        let (result, _) = execute(args, &client, OutputFormat::AsciiTable).await;
        result.unwrap();
        assert_eq!(*client.requests.borrow(), [request], "{args:?}");
    }
}

#[tokio::test]
async fn the_profile_table_shows_each_class_and_setting_with_the_version_to_match() {
    let client = FakeClient {
        profiles: vec![
            profile(
                NAME,
                &[DELL, LENOVO],
                json!({"numa_zones_per_socket": 2, "grace_egm": false}),
            ),
            profile("egm-on", &["nvidia_gb200-nvl"], json!({"grace_egm": true})),
        ],
        ..Default::default()
    };

    let (result, output) = execute(&["list"], &client, OutputFormat::AsciiTable).await;
    result.unwrap();
    assert_eq!(
        rows(&output),
        [
            vec![
                "NAME",
                "HARDWARE CLASSES",
                "SETTINGS",
                "VERSION",
                "UPDATED BY"
            ],
            vec![
                NAME,
                DELL,
                "grace_egm=false",
                VERSION,
                "operator@example.com"
            ],
            vec!["", LENOVO, "numa_zones_per_socket=2", "", ""],
            vec![
                "egm-on",
                "nvidia_gb200-nvl",
                "grace_egm=true",
                VERSION,
                "operator@example.com"
            ],
        ]
    );

    let (result, output) = execute(&["get", NAME], &client, OutputFormat::Json).await;
    result.unwrap();
    let reported: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(
        reported,
        json!({
            "name": NAME,
            "hardware_classes": [DELL, LENOVO],
            "settings": {"numa_zones_per_socket": 2, "grace_egm": false},
            "version": VERSION,
            "updated_at": "1970-01-01T00:00:00Z",
            "updated_by": "operator@example.com",
        })
    );

    let (result, _) = execute(&["list"], &client, OutputFormat::Csv).await;
    assert!(result.is_err());
}
