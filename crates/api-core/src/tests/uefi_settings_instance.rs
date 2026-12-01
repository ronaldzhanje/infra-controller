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

use ::rpc::forge as rpc;
use ::rpc::forge::forge_server::Forge;
use carbide_uuid::instance::InstanceId;
use carbide_uuid::network::NetworkSegmentId;
use model::instance::uefi_settings::InstanceUefiSettingsPhase;
use model::site_explorer::ServiceRoot;
use prost_types::value::Kind;
use serde_json::json;
use tonic::{Code, Request, Status};

use crate::cfg::file::BmcBackend;
use crate::test_support::fixture_config::MOCK_HOST_HARDWARE_CLASS;
use crate::tests::common::api_fixtures::instance::{
    default_os_config, default_tenant_config, single_interface_network_config,
};
use crate::tests::common::api_fixtures::{
    TestEnv, TestEnvOverrides, TestManagedHost, create_managed_host,
    create_test_env_with_overrides, get_config,
};

const NAME: &str = "numa-2-zones";

async fn test_env(pool: sqlx::PgPool, bmc_backend: BmcBackend) -> TestEnv {
    let mut config = get_config();
    config.bmc_backend = bmc_backend;
    create_test_env_with_overrides(pool, TestEnvOverrides::with_config(config)).await
}

fn value(kind: Kind) -> prost_types::Value {
    prost_types::Value { kind: Some(kind) }
}

fn text(value_text: &str) -> prost_types::Value {
    value(Kind::StringValue(value_text.to_string()))
}

fn numa_zones(zones: f64) -> HashMap<String, prost_types::Value> {
    HashMap::from([(
        "numa_zones_per_socket".to_string(),
        value(Kind::NumberValue(zones)),
    )])
}

async fn reports_service_root(env: &TestEnv, host: &TestManagedHost, vendor: &str) {
    let address = host
        .host()
        .db_machine(&env.pool)
        .await
        .status
        .bmc_info
        .ip
        .expect("the mock host has a BMC address");
    let mut txn = env.db_txn().await;
    let endpoint = db::explored_endpoints::find_by_ips(txn.as_mut(), vec![address])
        .await
        .unwrap()
        .pop()
        .expect("the mock host's BMC was explored");
    let mut report = endpoint.report;
    report.service_root = Some(ServiceRoot {
        vendor: Some(vendor.to_string()),
        ..Default::default()
    });
    assert_eq!(
        db::explored_endpoints::try_update(
            address,
            endpoint.report_version,
            &report,
            endpoint.waiting_for_explorer_refresh,
            txn.as_mut(),
        )
        .await
        .unwrap(),
        db::ConditionalWrite::Applied(())
    );
    txn.commit().await.unwrap();
}

async fn save_baseline(env: &TestEnv, settings: HashMap<String, prost_types::Value>) {
    env.api
        .create_uefi_settings_baseline(Request::new(rpc::CreateUefiSettingsBaselineRequest {
            hardware_class: MOCK_HOST_HARDWARE_CLASS.to_string(),
            settings,
        }))
        .await
        .unwrap();
}

async fn save_profile(env: &TestEnv, name: &str, hardware_class: &str) -> rpc::UefiSettingsProfile {
    env.api
        .create_uefi_settings_profile(Request::new(rpc::CreateUefiSettingsProfileRequest {
            name: name.to_string(),
            hardware_classes: vec![hardware_class.to_string()],
            settings: numa_zones(2.0),
        }))
        .await
        .unwrap()
        .into_inner()
}

async fn dell_host_with_profile(env: &TestEnv) -> (TestManagedHost, rpc::UefiSettingsProfile) {
    let host = create_managed_host(env).await;
    reports_service_root(env, &host, "Dell").await;
    save_baseline(
        env,
        HashMap::from([
            ("SubNumaCluster".to_string(), text("Disabled")),
            ("LogicalProc".to_string(), text("Enabled")),
        ]),
    )
    .await;
    let profile = save_profile(env, NAME, MOCK_HOST_HARDWARE_CLASS).await;
    boot_configuration_verified(env, &host).await;
    (host, profile)
}

async fn boot_configuration_verified(env: &TestEnv, host: &TestManagedHost) {
    let machine = host.host().db_machine(&env.pool).await;
    let version = machine
        .config
        .desired_boot_interface
        .as_ref()
        .expect("the mock host has a desired boot interface")
        .version;
    let mut txn = env.db_txn().await;
    assert_eq!(
        db::machine_desired_boot_interface::mark_verified(
            txn.as_mut(),
            &host.host().id,
            version,
            chrono::Utc::now(),
        )
        .await
        .unwrap(),
        db::ConditionalWrite::Applied(())
    );
    txn.commit().await.unwrap();
}

async fn allocate(
    env: &TestEnv,
    host: &TestManagedHost,
    segment_id: NetworkSegmentId,
    profile: Option<&str>,
) -> Result<InstanceId, Status> {
    env.api
        .allocate_instance(Request::new(rpc::InstanceAllocationRequest {
            instance_id: None,
            machine_id: Some(host.host().id),
            instance_type_id: None,
            config: Some(rpc::InstanceConfig {
                tenant: Some(default_tenant_config()),
                os: Some(default_os_config()),
                network: Some(single_interface_network_config(segment_id)),
                uefi_settings_profile: profile.map(str::to_string),
                ..Default::default()
            }),
            metadata: None,
            allow_unhealthy_machine: false,
            external_validation_request_id: None,
        }))
        .await
        .map(|response| response.into_inner().id.expect("an instance ID"))
}

async fn rpc_instance(env: &TestEnv, instance_id: InstanceId) -> rpc::Instance {
    env.api
        .find_instances_by_ids(Request::new(rpc::InstancesByIdsRequest {
            instance_ids: vec![instance_id],
        }))
        .await
        .unwrap()
        .into_inner()
        .instances
        .remove(0)
}

fn refused(status: Status, code: Code, contains: &str) {
    assert_eq!(status.code(), code, "{status}");
    assert!(status.message().contains(contains), "{}", status.message());
}

#[crate::sqlx_test]
async fn an_instance_keeps_the_profile_and_baseline_it_was_created_with(pool: sqlx::PgPool) {
    let env = test_env(pool, BmcBackend::Drivers).await;
    let segment_id = env.create_vpc_and_tenant_segment().await;
    let (host, profile) = dell_host_with_profile(&env).await;

    let instance_id = allocate(&env, &host, segment_id, Some(NAME)).await.unwrap();

    let stored = db::instance::find_by_id(&env.pool, instance_id)
        .await
        .unwrap()
        .unwrap();
    let held = stored
        .uefi_settings
        .clone()
        .expect("the instance holds a copy");
    assert_eq!(held.hardware_class, MOCK_HOST_HARDWARE_CLASS);
    assert_eq!(held.profile, NAME);
    assert_eq!(held.profile_version.to_string(), profile.version);
    assert_eq!(
        held.attributes,
        BTreeMap::from([("SubNumaCluster".to_string(), json!("2-Way"))])
    );
    assert_eq!(
        held.baseline.attributes,
        BTreeMap::from([
            ("LogicalProc".to_string(), json!("Enabled")),
            ("SubNumaCluster".to_string(), json!("Disabled")),
        ])
    );
    assert_eq!(
        stored.uefi_settings_status.phase,
        InstanceUefiSettingsPhase::Pending
    );

    let instance = rpc_instance(&env, instance_id).await;
    assert_eq!(
        instance.config.unwrap().uefi_settings_profile.as_deref(),
        Some(NAME)
    );
    let status = instance.status.unwrap().uefi_settings.unwrap();
    assert_eq!(status.profile, NAME);
    assert_eq!(status.profile_version, profile.version);
    assert_eq!(status.hardware_class, MOCK_HOST_HARDWARE_CLASS);
    assert_eq!(status.phase(), rpc::InstanceUefiSettingsPhase::Pending);
    assert!(status.drift.is_empty());

    env.api
        .update_uefi_settings_profile(Request::new(rpc::UpdateUefiSettingsProfileRequest {
            name: NAME.to_string(),
            hardware_classes: vec![MOCK_HOST_HARDWARE_CLASS.to_string()],
            settings: numa_zones(1.0),
            if_version_match: None,
        }))
        .await
        .unwrap();
    env.api
        .update_uefi_settings_baseline(Request::new(rpc::UpdateUefiSettingsBaselineRequest {
            hardware_class: MOCK_HOST_HARDWARE_CLASS.to_string(),
            settings: HashMap::from([
                ("SubNumaCluster".to_string(), text("Disabled")),
                ("LogicalProc".to_string(), text("Disabled")),
            ]),
            if_version_match: None,
        }))
        .await
        .unwrap();
    env.api
        .delete_uefi_settings_profile(Request::new(rpc::DeleteUefiSettingsProfileRequest {
            name: NAME.to_string(),
            if_version_match: None,
        }))
        .await
        .unwrap();

    let after = db::instance::find_by_id(&env.pool, instance_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after.uefi_settings,
        Some(held),
        "later edits and a delete leave the copy alone"
    );
}

#[crate::sqlx_test]
async fn creation_is_refused_for_a_profile_that_does_not_exist(pool: sqlx::PgPool) {
    let env = test_env(pool, BmcBackend::Drivers).await;
    let segment_id = env.create_vpc_and_tenant_segment().await;
    let (host, _) = dell_host_with_profile(&env).await;

    let error = allocate(&env, &host, segment_id, Some("numa-8-zones"))
        .await
        .unwrap_err();
    refused(
        error,
        Code::FailedPrecondition,
        "UEFI settings profile 'numa-8-zones' does not exist; `nico-admin-cli uefi-settings \
         profile list` shows the profiles",
    );
    assert!(
        db::instance::find_id_by_machine_id(&env.pool, &host.host().id.into())
            .await
            .unwrap()
            .is_none()
    );
}

#[crate::sqlx_test]
async fn creation_is_refused_for_a_profile_without_the_machines_hardware_class(pool: sqlx::PgPool) {
    let env = test_env(pool, BmcBackend::Drivers).await;
    let segment_id = env.create_vpc_and_tenant_segment().await;
    let (host, _) = dell_host_with_profile(&env).await;
    let other_class = "dell-inc_poweredge-r750";
    let mut txn = env.db_txn().await;
    db::explored_endpoints::insert(
        "192.0.2.200".parse().unwrap(),
        &model::site_explorer::EndpointExplorationReport {
            hardware_class: Some(other_class.to_string()),
            service_root: Some(ServiceRoot {
                vendor: Some("Dell".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        false,
        &mut txn,
    )
    .await
    .unwrap();
    txn.commit().await.unwrap();
    env.api
        .create_uefi_settings_baseline(Request::new(rpc::CreateUefiSettingsBaselineRequest {
            hardware_class: other_class.to_string(),
            settings: HashMap::from([("SubNumaCluster".to_string(), text("Disabled"))]),
        }))
        .await
        .unwrap();
    save_profile(&env, "r750-numa", other_class).await;

    let error = allocate(&env, &host, segment_id, Some("r750-numa"))
        .await
        .unwrap_err();
    refused(
        error,
        Code::FailedPrecondition,
        &format!(
            "UEFI settings profile 'r750-numa' cannot be applied to machine {}: it does not \
             support the machine's hardware class '{MOCK_HOST_HARDWARE_CLASS}'; pick a profile \
             that lists '{MOCK_HOST_HARDWARE_CLASS}', or add '{MOCK_HOST_HARDWARE_CLASS}' to \
             'r750-numa'",
            host.host().id
        ),
    );
}

#[crate::sqlx_test]
async fn creation_is_refused_when_the_machines_drivers_cannot_map_the_profile(pool: sqlx::PgPool) {
    let mut config = get_config();
    config.bmc_backend = BmcBackend::Drivers;
    config.bmc_driver_rules = [serde_json::from_value(json!({
        "id": "site-no-bios",
        "matchers": [{
            "field": "service_root_vendor",
            "pattern": {"kind": "exact", "value": "Acme"},
        }],
        "selections": {"bios": "unsupported"},
    }))
    .unwrap()]
    .into();
    let env = create_test_env_with_overrides(pool, TestEnvOverrides::with_config(config)).await;
    let segment_id = env.create_vpc_and_tenant_segment().await;
    let (host, _) = dell_host_with_profile(&env).await;
    reports_service_root(&env, &host, "Acme").await;

    let error = allocate(&env, &host, segment_id, Some(NAME))
        .await
        .unwrap_err();
    let address = host
        .host()
        .db_machine(&env.pool)
        .await
        .status
        .bmc_info
        .ip
        .unwrap();
    refused(
        error,
        Code::FailedPrecondition,
        &format!(
            "UEFI settings profile '{NAME}' cannot be applied to machine {}: hardware class \
             '{MOCK_HOST_HARDWARE_CLASS}' has no BIOS driver on BMC {address}, so NICo cannot \
             write UEFI settings there",
            host.host().id
        ),
    );
}

#[crate::sqlx_test]
async fn creation_is_refused_on_a_libredfish_site(pool: sqlx::PgPool) {
    let env = test_env(pool, BmcBackend::Libredfish).await;
    let segment_id = env.create_vpc_and_tenant_segment().await;
    let host = create_managed_host(&env).await;

    let error = allocate(&env, &host, segment_id, Some(NAME))
        .await
        .unwrap_err();
    refused(
        error,
        Code::FailedPrecondition,
        &format!(
            "UEFI settings profile '{NAME}' cannot be applied on this site: it uses the \
             libredfish BMC backend; set bmc_backend = \"drivers\", or create the instance \
             without a profile"
        ),
    );
}

#[crate::sqlx_test]
async fn a_baseline_update_cannot_drop_a_setting_a_held_profile_changes(pool: sqlx::PgPool) {
    let env = test_env(pool, BmcBackend::Drivers).await;
    let segment_id = env.create_vpc_and_tenant_segment().await;
    let (host, profile) = dell_host_with_profile(&env).await;
    let instance_id = allocate(&env, &host, segment_id, Some(NAME)).await.unwrap();
    env.api
        .delete_uefi_settings_profile(Request::new(rpc::DeleteUefiSettingsProfileRequest {
            name: NAME.to_string(),
            if_version_match: None,
        }))
        .await
        .unwrap();

    let error = env
        .api
        .update_uefi_settings_baseline(Request::new(rpc::UpdateUefiSettingsBaselineRequest {
            hardware_class: MOCK_HOST_HARDWARE_CLASS.to_string(),
            settings: HashMap::from([("LogicalProc".to_string(), text("Enabled"))]),
            if_version_match: None,
        }))
        .await
        .unwrap_err();
    refused(
        error,
        Code::FailedPrecondition,
        &format!(
            "instance {instance_id} holds UEFI settings profile '{NAME}' version {}, which \
             changes SubNumaCluster on hardware class '{MOCK_HOST_HARDWARE_CLASS}', and its \
             release restores the baseline's value; keep SubNumaCluster in the baseline until \
             that instance is released",
            profile.version
        ),
    );

    env.api
        .update_uefi_settings_baseline(Request::new(rpc::UpdateUefiSettingsBaselineRequest {
            hardware_class: MOCK_HOST_HARDWARE_CLASS.to_string(),
            settings: HashMap::from([("SubNumaCluster".to_string(), text("Disabled"))]),
            if_version_match: None,
        }))
        .await
        .expect("a baseline that keeps the held setting is accepted");
}

#[crate::sqlx_test]
async fn a_config_update_keeps_the_profile_and_refuses_another(pool: sqlx::PgPool) {
    let env = test_env(pool, BmcBackend::Drivers).await;
    let segment_id = env.create_vpc_and_tenant_segment().await;
    let (host, _) = dell_host_with_profile(&env).await;
    let instance_id = allocate(&env, &host, segment_id, Some(NAME)).await.unwrap();
    let instance = rpc_instance(&env, instance_id).await;
    let mut config = instance.config.clone().unwrap();
    config.uefi_settings_profile = None;

    let updated = env
        .api
        .update_instance_config(Request::new(rpc::InstanceConfigUpdateRequest {
            instance_id: Some(instance_id),
            if_version_match: None,
            config: Some(config.clone()),
            metadata: instance.metadata.clone(),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        updated.config.unwrap().uefi_settings_profile.as_deref(),
        Some(NAME)
    );

    config.uefi_settings_profile = Some("numa-4-zones".to_string());
    let error = env
        .api
        .update_instance_config(Request::new(rpc::InstanceConfigUpdateRequest {
            instance_id: Some(instance_id),
            if_version_match: None,
            config: Some(config),
            metadata: instance.metadata,
        }))
        .await
        .unwrap_err();
    refused(
        error,
        Code::InvalidArgument,
        "InstanceConfig::uefi_settings_profile is set when the instance is created",
    );
}
