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

mod args;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

pub(crate) use args::Cmd;
use args::{Create, Delete, Get, HardwareClasses, List, Settings, Update};
use model::uefi_settings::{
    CommonUefiSettings, validate_baseline_hardware_class, validate_profile_hardware_classes,
    validate_profile_name,
};
use prettytable::{Table, row};
use rpc::admin_cli::OutputFormat;
use rpc::forge::{
    CreateUefiSettingsProfileRequest, DeleteUefiSettingsProfileRequest,
    GetUefiSettingsProfileRequest, ListUefiSettingsProfilesRequest, UefiSettingsProfile,
    UpdateUefiSettingsProfileRequest,
};
use rpc::model::uefi_settings::{json_value, proto_value};
use serde::Serialize;
use serde_json::Value;
use tonic::Status;

use super::{settings_map, write_output};
use crate::cfg::run::Run;
use crate::cfg::runtime::RuntimeContext;
use crate::errors::{CarbideCliError, CarbideCliResult};
use crate::rpc::ApiClient;

const WHAT: &str = "UEFI settings profiles";

trait ProfileClient {
    async fn list(
        &self,
        request: ListUefiSettingsProfilesRequest,
    ) -> Result<Vec<UefiSettingsProfile>, Status>;
    async fn get(
        &self,
        request: GetUefiSettingsProfileRequest,
    ) -> Result<UefiSettingsProfile, Status>;
    async fn create(
        &self,
        request: CreateUefiSettingsProfileRequest,
    ) -> Result<UefiSettingsProfile, Status>;
    async fn update(
        &self,
        request: UpdateUefiSettingsProfileRequest,
    ) -> Result<UefiSettingsProfile, Status>;
    async fn delete(&self, request: DeleteUefiSettingsProfileRequest) -> Result<(), Status>;
}

impl ProfileClient for ApiClient {
    async fn list(
        &self,
        request: ListUefiSettingsProfilesRequest,
    ) -> Result<Vec<UefiSettingsProfile>, Status> {
        Ok(self.0.list_uefi_settings_profiles(request).await?.profiles)
    }

    async fn get(
        &self,
        request: GetUefiSettingsProfileRequest,
    ) -> Result<UefiSettingsProfile, Status> {
        self.0.get_uefi_settings_profile(request).await
    }

    async fn create(
        &self,
        request: CreateUefiSettingsProfileRequest,
    ) -> Result<UefiSettingsProfile, Status> {
        self.0.create_uefi_settings_profile(request).await
    }

    async fn update(
        &self,
        request: UpdateUefiSettingsProfileRequest,
    ) -> Result<UefiSettingsProfile, Status> {
        self.0.update_uefi_settings_profile(request).await
    }

    async fn delete(&self, request: DeleteUefiSettingsProfileRequest) -> Result<(), Status> {
        self.0.delete_uefi_settings_profile(request).await?;
        Ok(())
    }
}

impl Run for List {
    async fn run(self, ctx: &mut RuntimeContext) -> CarbideCliResult<()> {
        self.execute(&ctx.api_client, ctx.config.format, &mut ctx.output_file)
            .await
    }
}

impl Run for Get {
    async fn run(self, ctx: &mut RuntimeContext) -> CarbideCliResult<()> {
        self.execute(&ctx.api_client, ctx.config.format, &mut ctx.output_file)
            .await
    }
}

impl Run for Create {
    async fn run(self, ctx: &mut RuntimeContext) -> CarbideCliResult<()> {
        self.execute(&ctx.api_client, ctx.config.format, &mut ctx.output_file)
            .await
    }
}

impl Run for Update {
    async fn run(self, ctx: &mut RuntimeContext) -> CarbideCliResult<()> {
        self.execute(&ctx.api_client, ctx.config.format, &mut ctx.output_file)
            .await
    }
}

impl Run for Delete {
    async fn run(self, ctx: &mut RuntimeContext) -> CarbideCliResult<()> {
        self.execute(&ctx.api_client).await
    }
}

impl List {
    async fn execute(
        self,
        client: &impl ProfileClient,
        format: OutputFormat,
        output: &mut Box<dyn tokio::io::AsyncWrite + Unpin>,
    ) -> CarbideCliResult<()> {
        if let Some(hardware_class) = &self.hardware_class {
            validate_baseline_hardware_class(hardware_class)
                .map_err(|error| CarbideCliError::GenericError(error.to_string()))?;
        }
        let profiles = client
            .list(ListUefiSettingsProfilesRequest {
                hardware_class: self.hardware_class,
            })
            .await?;
        let views = profiles
            .into_iter()
            .map(ProfileView::try_from)
            .collect::<CarbideCliResult<Vec<_>>>()?;
        let table = profile_table(&views);
        write_output(&views, table, WHAT, format, output).await
    }
}

impl Get {
    async fn execute(
        self,
        client: &impl ProfileClient,
        format: OutputFormat,
        output: &mut Box<dyn tokio::io::AsyncWrite + Unpin>,
    ) -> CarbideCliResult<()> {
        let profile = client
            .get(GetUefiSettingsProfileRequest { name: self.name })
            .await?;
        write_profile(profile, format, output).await
    }
}

impl Create {
    async fn execute(
        self,
        client: &impl ProfileClient,
        format: OutputFormat,
        output: &mut Box<dyn tokio::io::AsyncWrite + Unpin>,
    ) -> CarbideCliResult<()> {
        let (name, hardware_classes, settings) =
            validated(self.name, self.hardware_classes, self.settings)?;

        let profile = client
            .create(CreateUefiSettingsProfileRequest {
                name,
                hardware_classes,
                settings: settings
                    .settings
                    .iter()
                    .map(|(name, value)| (name.clone(), proto_value(value)))
                    .collect(),
            })
            .await?;
        write_profile(profile, format, output).await
    }
}

impl Update {
    async fn execute(
        self,
        client: &impl ProfileClient,
        format: OutputFormat,
        output: &mut Box<dyn tokio::io::AsyncWrite + Unpin>,
    ) -> CarbideCliResult<()> {
        let (name, hardware_classes, settings) =
            validated(self.name, self.hardware_classes, self.settings)?;

        let profile = client
            .update(UpdateUefiSettingsProfileRequest {
                name,
                hardware_classes,
                settings: settings
                    .settings
                    .iter()
                    .map(|(name, value)| (name.clone(), proto_value(value)))
                    .collect(),
                if_version_match: self.if_version_match,
            })
            .await?;
        write_profile(profile, format, output).await
    }
}

impl Delete {
    async fn execute(self, client: &impl ProfileClient) -> CarbideCliResult<()> {
        let name = self.name.clone();
        client
            .delete(DeleteUefiSettingsProfileRequest {
                name: self.name,
                if_version_match: self.if_version_match,
            })
            .await?;

        eprintln!("Removed the UEFI settings profile {name}");
        Ok(())
    }
}

fn validated(
    name: String,
    hardware_classes: HardwareClasses,
    settings: Settings,
) -> CarbideCliResult<(String, Vec<String>, CommonUefiSettings)> {
    let invalid =
        |error: model::ConfigValidationError| CarbideCliError::GenericError(error.to_string());
    validate_profile_name(&name).map_err(invalid)?;
    validate_profile_hardware_classes(&hardware_classes.hardware_classes).map_err(invalid)?;
    let settings = CommonUefiSettings {
        settings: settings_map(settings.set, settings.file)?,
    };
    settings.validate().map_err(invalid)?;
    Ok((name, hardware_classes.hardware_classes, settings))
}

#[derive(Serialize)]
struct ProfileView {
    name: String,
    hardware_classes: Vec<String>,
    settings: BTreeMap<String, Value>,
    version: String,
    updated_at: Option<String>,
    updated_by: String,
}

impl TryFrom<UefiSettingsProfile> for ProfileView {
    type Error = CarbideCliError;

    fn try_from(profile: UefiSettingsProfile) -> Result<Self, Self::Error> {
        let settings = profile
            .settings
            .into_iter()
            .map(|(name, value)| json_value(&name, value).map(|value| (name, value)))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            name: profile.name,
            hardware_classes: profile.hardware_classes,
            settings,
            version: profile.version,
            updated_at: profile.updated_at.map(|at| at.to_string()),
            updated_by: profile.updated_by,
        })
    }
}

fn profile_table(profiles: &[ProfileView]) -> Table {
    let mut table = Table::new();
    table.set_titles(row![
        "NAME",
        "HARDWARE CLASSES",
        "SETTINGS",
        "VERSION",
        "UPDATED BY"
    ]);
    for profile in profiles {
        let settings: Vec<String> = profile
            .settings
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        table.add_row(row![
            profile.name,
            profile.hardware_classes.join("\n"),
            settings.join("\n"),
            profile.version,
            profile.updated_by,
        ]);
    }
    table
}

async fn write_profile(
    profile: UefiSettingsProfile,
    format: OutputFormat,
    output: &mut Box<dyn tokio::io::AsyncWrite + Unpin>,
) -> CarbideCliResult<()> {
    let view = ProfileView::try_from(profile)?;
    let table = profile_table(std::slice::from_ref(&view));
    write_output(&view, table, WHAT, format, output).await
}
