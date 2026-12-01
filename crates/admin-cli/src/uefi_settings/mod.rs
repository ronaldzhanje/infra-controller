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

mod baseline;
mod profile;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use clap::Parser;
use eyre::WrapErr;
use prettytable::Table;
use rpc::admin_cli::OutputFormat;
use serde::Serialize;
use serde_json::Value;

use crate::cfg::dispatch::Dispatch;
use crate::errors::{CarbideCliError, CarbideCliResult};
use crate::{async_write, async_writeln};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Setting {
    name: String,
    value: Value,
}

fn parse_setting(text: &str) -> Result<Setting, String> {
    let (name, value) = text
        .split_once('=')
        .ok_or_else(|| format!("expected NAME=VALUE, got '{text}'"))?;
    let value = match value {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ => value
            .parse::<i64>()
            .map(Value::from)
            .unwrap_or_else(|_| Value::String(value.to_string())),
    };
    Ok(Setting {
        name: name.to_string(),
        value,
    })
}

fn settings_map(
    set: Vec<Setting>,
    file: Option<PathBuf>,
) -> CarbideCliResult<BTreeMap<String, Value>> {
    if let Some(path) = file {
        return Ok(read_settings_file(&path)?);
    }
    let mut settings = BTreeMap::new();
    for setting in set {
        if settings
            .insert(setting.name.clone(), setting.value)
            .is_some()
        {
            return Err(CarbideCliError::GenericError(format!(
                "setting {} is given more than once",
                setting.name
            )));
        }
    }
    Ok(settings)
}

fn read_settings_file(path: &Path) -> eyre::Result<BTreeMap<String, Value>> {
    let json = std::fs::read_to_string(path).wrap_err_with(|| {
        format!(
            "while attempting to read UEFI settings from {}",
            path.display()
        )
    })?;
    serde_json::from_str(&json).wrap_err_with(|| {
        format!(
            "while attempting to parse {} as one JSON object of setting name to value",
            path.display()
        )
    })
}

async fn write_output<T: Serialize>(
    view: &T,
    table: Table,
    what: &str,
    format: OutputFormat,
    output: &mut Box<dyn tokio::io::AsyncWrite + Unpin>,
) -> CarbideCliResult<()> {
    match format {
        OutputFormat::Json => async_writeln!(output, "{}", serde_json::to_string_pretty(view)?)?,
        OutputFormat::Yaml => async_writeln!(output, "{}", serde_yaml::to_string(view)?)?,
        OutputFormat::AsciiTable => async_write!(output, "{table}")?,
        OutputFormat::Csv => {
            return Err(CarbideCliError::GenericError(format!(
                "CSV is not supported for {what}"
            )));
        }
    }
    Ok(())
}

#[derive(Dispatch, Parser, Debug)]
pub(crate) enum Cmd {
    #[dispatch]
    #[clap(
        subcommand,
        about = "Manage the UEFI settings baseline stored for each hardware class"
    )]
    Baseline(baseline::Cmd),
    #[dispatch]
    #[clap(
        subcommand,
        about = "Manage the UEFI settings profiles tenants pick for their instances"
    )]
    Profile(profile::Cmd),
}
