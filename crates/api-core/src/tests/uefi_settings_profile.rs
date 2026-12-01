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
use std::collections::HashMap;

use ::rpc::forge as rpc;
use ::rpc::forge::forge_server::Forge;
use model::site_explorer::{EndpointExplorationReport, ServiceRoot};
use prost_types::value::Kind;
use tonic::{Code, Request};

use crate::cfg::file::BmcBackend;
use crate::tests::common::api_fixtures::{
    TestEnv, TestEnvOverrides, create_test_env_with_overrides, get_config,
};

const LENOVO: &str = "lenovo_thinksystem-sr680a-v3";
const DELL: &str = "dell-inc_poweredge-r750";
const SUPERMICRO: &str = "supermicro_sys-821ge-tnhr";
const GB200: &str = "nvidia_gb200-nvl";
const NAME: &str = "numa-2-zones";

async fn test_env(pool: sqlx::PgPool, bmc_backend: BmcBackend) -> TestEnv {
    let mut config = get_config();
    config.bmc_backend = bmc_backend;
    create_test_env_with_overrides(pool, TestEnvOverrides::with_config(config)).await
}

async fn explored(
    env: &TestEnv,
    address: &str,
    hardware_class: &str,
    vendor: Option<&str>,
    product: Option<&str>,
) {
    let report = EndpointExplorationReport {
        hardware_class: Some(hardware_class.to_string()),
        service_root: Some(ServiceRoot {
            vendor: vendor.map(str::to_string),
            product: product.map(str::to_string),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut txn = env.db_txn().await;
    db::explored_endpoints::insert(address.parse().unwrap(), &report, false, &mut txn)
        .await
        .unwrap();
    txn.commit().await.unwrap();
}

fn settings(entries: &[(&str, Kind)]) -> HashMap<String, prost_types::Value> {
    entries
        .iter()
        .map(|(name, kind)| {
            (
                name.to_string(),
                prost_types::Value {
                    kind: Some(kind.clone()),
                },
            )
        })
        .collect()
}

fn text(value: &str) -> Kind {
    Kind::StringValue(value.to_string())
}

fn numa_zones(zones: f64) -> HashMap<String, prost_types::Value> {
    settings(&[("numa_zones_per_socket", Kind::NumberValue(zones))])
}

fn classes(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

async fn create_baseline(
    env: &TestEnv,
    hardware_class: &str,
    settings: HashMap<String, prost_types::Value>,
) -> rpc::UefiSettingsBaseline {
    env.api
        .create_uefi_settings_baseline(Request::new(rpc::CreateUefiSettingsBaselineRequest {
            hardware_class: hardware_class.to_string(),
            settings,
        }))
        .await
        .unwrap()
        .into_inner()
}

async fn create(
    env: &TestEnv,
    name: &str,
    hardware_classes: &[&str],
    settings: HashMap<String, prost_types::Value>,
) -> Result<rpc::UefiSettingsProfile, tonic::Status> {
    env.api
        .create_uefi_settings_profile(Request::new(rpc::CreateUefiSettingsProfileRequest {
            name: name.to_string(),
            hardware_classes: classes(hardware_classes),
            settings,
        }))
        .await
        .map(tonic::Response::into_inner)
}

async fn update(
    env: &TestEnv,
    name: &str,
    hardware_classes: &[&str],
    settings: HashMap<String, prost_types::Value>,
    if_version_match: Option<String>,
) -> Result<rpc::UefiSettingsProfile, tonic::Status> {
    env.api
        .update_uefi_settings_profile(Request::new(rpc::UpdateUefiSettingsProfileRequest {
            name: name.to_string(),
            hardware_classes: classes(hardware_classes),
            settings,
            if_version_match,
        }))
        .await
        .map(tonic::Response::into_inner)
}

async fn delete(
    env: &TestEnv,
    name: &str,
    if_version_match: Option<String>,
) -> Result<(), tonic::Status> {
    env.api
        .delete_uefi_settings_profile(Request::new(rpc::DeleteUefiSettingsProfileRequest {
            name: name.to_string(),
            if_version_match,
        }))
        .await
        .map(|_| ())
}

async fn list(
    env: &TestEnv,
    hardware_class: Option<&str>,
) -> Result<Vec<rpc::UefiSettingsProfile>, tonic::Status> {
    env.api
        .list_uefi_settings_profiles(Request::new(rpc::ListUefiSettingsProfilesRequest {
            hardware_class: hardware_class.map(str::to_string),
        }))
        .await
        .map(|response| response.into_inner().profiles)
}

async fn lenovo_with_baseline(env: &TestEnv) {
    explored(env, "192.0.2.10", LENOVO, Some("Lenovo"), None).await;
    create_baseline(
        env,
        LENOVO,
        settings(&[("Processors_SNC", text("Disabled"))]),
    )
    .await;
}

#[crate::sqlx_test]
async fn a_profile_round_trips_and_honours_the_version_the_caller_read(pool: sqlx::PgPool) {
    let env = test_env(pool, BmcBackend::Drivers).await;
    lenovo_with_baseline(&env).await;
    explored(&env, "192.0.2.20", DELL, Some("Dell"), None).await;
    create_baseline(
        &env,
        DELL,
        settings(&[("SubNumaCluster", text("Disabled"))]),
    )
    .await;

    let created = create(&env, NAME, &[LENOVO, DELL], numa_zones(2.0))
        .await
        .unwrap();
    assert_eq!(created.name, NAME);
    assert_eq!(created.hardware_classes, [DELL, LENOVO]);
    assert_eq!(created.settings, numa_zones(2.0));
    assert!(!created.version.is_empty());
    assert!(!created.updated_by.is_empty());
    assert_eq!(
        create(&env, NAME, &[LENOVO], numa_zones(2.0))
            .await
            .unwrap_err()
            .code(),
        Code::AlreadyExists
    );

    let fetched = env
        .api
        .get_uefi_settings_profile(Request::new(rpc::GetUefiSettingsProfileRequest {
            name: NAME.to_string(),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(fetched, created);
    assert_eq!(
        list(&env, None).await.unwrap(),
        std::slice::from_ref(&created)
    );
    assert_eq!(
        list(&env, Some(DELL)).await.unwrap(),
        std::slice::from_ref(&created)
    );
    assert!(list(&env, Some(SUPERMICRO)).await.unwrap().is_empty());
    assert_eq!(
        list(&env, Some("any")).await.unwrap_err().code(),
        Code::InvalidArgument
    );

    let updated = update(&env, NAME, &[LENOVO], numa_zones(4.0), None)
        .await
        .unwrap();
    assert_eq!(updated.hardware_classes, [LENOVO]);
    assert_eq!(updated.settings, numa_zones(4.0));
    assert_ne!(updated.version, created.version);
    assert!(list(&env, Some(DELL)).await.unwrap().is_empty());
    assert_eq!(
        update(
            &env,
            NAME,
            &[LENOVO],
            numa_zones(1.0),
            Some(created.version.clone())
        )
        .await
        .unwrap_err()
        .code(),
        Code::FailedPrecondition
    );
    assert_eq!(
        update(&env, "absent", &[LENOVO], numa_zones(1.0), None)
            .await
            .unwrap_err()
            .code(),
        Code::NotFound
    );

    assert_eq!(
        delete(&env, NAME, Some(created.version))
            .await
            .unwrap_err()
            .code(),
        Code::FailedPrecondition
    );
    delete(&env, NAME, Some(updated.version)).await.unwrap();
    assert_eq!(
        delete(&env, NAME, None).await.unwrap_err().code(),
        Code::NotFound
    );
    assert!(list(&env, None).await.unwrap().is_empty());
}

#[crate::sqlx_test]
async fn a_profile_names_common_settings_with_values_of_their_type(pool: sqlx::PgPool) {
    let env = test_env(pool, BmcBackend::Drivers).await;
    lenovo_with_baseline(&env).await;

    for (settings, message) in [
        (
            settings(&[("Processors_SNC", text("SNC2"))]),
            "UEFI setting 'Processors_SNC' is not a common setting; a profile names one of \
             numa_zones_per_socket, grace_egm",
        ),
        (
            settings(&[("numa_zones_per_socket", text("2"))]),
            "UEFI setting numa_zones_per_socket takes a whole number of NUMA zones per socket, \
             not \"2\"",
        ),
        (
            settings(&[("grace_egm", text("off"))]),
            "UEFI setting grace_egm takes true or false, not \"off\"",
        ),
    ] {
        let error = create(&env, NAME, &[LENOVO], settings).await.unwrap_err();
        assert_eq!(error.code(), Code::InvalidArgument);
        assert_eq!(error.message(), message);
    }
    for (name, hardware_classes) in [
        ("Numa 2", vec![LENOVO]),
        (NAME, vec![]),
        (NAME, vec!["any"]),
        (NAME, vec!["unknown_nomodel"]),
        (NAME, vec![LENOVO, LENOVO]),
    ] {
        assert_eq!(
            create(&env, name, &hardware_classes, numa_zones(2.0))
                .await
                .unwrap_err()
                .code(),
            Code::InvalidArgument,
            "{name} {hardware_classes:?}"
        );
    }
    let error = create(
        &env,
        NAME,
        &["lenovo_thinksystem-sr650-v3"],
        numa_zones(2.0),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), Code::InvalidArgument);
    assert_eq!(
        error.message(),
        "no explored endpoint reports hardware class 'lenovo_thinksystem-sr650-v3'"
    );
    assert!(list(&env, None).await.unwrap().is_empty());
}

#[crate::sqlx_test]
async fn every_driver_of_a_class_maps_each_setting_and_value(pool: sqlx::PgPool) {
    let env = test_env(pool, BmcBackend::Drivers).await;
    lenovo_with_baseline(&env).await;

    let error = create(
        &env,
        NAME,
        &[LENOVO],
        settings(&[("grace_egm", Kind::BoolValue(false))]),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), Code::InvalidArgument);
    assert_eq!(
        error.message(),
        "BIOS driver lenovo-xcc-bios of hardware class 'lenovo_thinksystem-sr680a-v3' (BMC \
         192.0.2.10) maps no attribute for grace_egm; remove grace_egm or \
         'lenovo_thinksystem-sr680a-v3' from the profile, or add a grace_egm mapping to that \
         driver"
    );

    let error = create(&env, NAME, &[LENOVO], numa_zones(8.0))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::InvalidArgument);
    assert_eq!(
        error.message(),
        "BIOS driver lenovo-xcc-bios of hardware class 'lenovo_thinksystem-sr680a-v3' maps \
         numa_zones_per_socket to Processors_SNC for 1, 2, 4 only, not 8; use one of those \
         values, or add 8 to that driver's mapping"
    );

    explored(&env, "192.0.2.11", LENOVO, Some("Dell"), None).await;
    let error = create(&env, NAME, &[LENOVO], numa_zones(4.0))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::InvalidArgument);
    assert!(
        error
            .message()
            .starts_with("BIOS driver dell-idrac-bios of hardware class"),
        "{error:?}"
    );
    let error = create(&env, NAME, &[LENOVO], numa_zones(2.0))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::FailedPrecondition);
    assert_eq!(
        error.message(),
        "the UEFI settings baseline for hardware class 'lenovo_thinksystem-sr680a-v3' does not \
         set SubNumaCluster, which numa_zones_per_socket changes, so release could not put it \
         back; add SubNumaCluster to that baseline first"
    );
    env.api
        .update_uefi_settings_baseline(Request::new(rpc::UpdateUefiSettingsBaselineRequest {
            hardware_class: LENOVO.to_string(),
            settings: settings(&[
                ("Processors_SNC", text("Disabled")),
                ("SubNumaCluster", text("Disabled")),
            ]),
            if_version_match: None,
        }))
        .await
        .unwrap();
    create(&env, NAME, &[LENOVO], numa_zones(2.0))
        .await
        .unwrap();
}

#[crate::sqlx_test]
async fn grace_egm_maps_on_gb200_trays(pool: sqlx::PgPool) {
    let env = test_env(pool, BmcBackend::Drivers).await;
    explored(&env, "192.0.2.30", GB200, None, Some("GB200 NVL")).await;
    create_baseline(&env, GB200, settings(&[("EGM", Kind::BoolValue(false))])).await;

    let egm_on = settings(&[("grace_egm", Kind::BoolValue(true))]);
    let created = create(&env, "egm-on", &[GB200], egm_on.clone())
        .await
        .unwrap();
    assert_eq!(created.settings, egm_on);

    let error = create(&env, NAME, &[GB200], numa_zones(2.0))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::InvalidArgument);
    assert!(
        error
            .message()
            .starts_with("BIOS driver nvidia-gbx00-bios of hardware class 'nvidia_gb200-nvl'"),
        "{error:?}"
    );
}

#[crate::sqlx_test]
async fn a_profile_needs_a_baseline_that_sets_every_attribute_it_changes(pool: sqlx::PgPool) {
    let env = test_env(pool, BmcBackend::Drivers).await;
    explored(&env, "192.0.2.40", SUPERMICRO, Some("Supermicro"), None).await;

    let error = create(&env, NAME, &[SUPERMICRO], numa_zones(2.0))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::FailedPrecondition);
    assert_eq!(
        error.message(),
        "hardware class 'supermicro_sys-821ge-tnhr' has no UEFI settings baseline, so release \
         could not put back SNC_*; create a baseline for 'supermicro_sys-821ge-tnhr' that sets \
         SNC_* first"
    );

    create_baseline(
        &env,
        SUPERMICRO,
        settings(&[("NUMA_003B", text("Enabled"))]),
    )
    .await;
    let error = create(&env, NAME, &[SUPERMICRO], numa_zones(2.0))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::FailedPrecondition);
    assert_eq!(
        error.message(),
        "the UEFI settings baseline for hardware class 'supermicro_sys-821ge-tnhr' does not set \
         SNC_*, which numa_zones_per_socket changes, so release could not put it back; add SNC_* \
         to that baseline first"
    );

    env.api
        .update_uefi_settings_baseline(Request::new(rpc::UpdateUefiSettingsBaselineRequest {
            hardware_class: SUPERMICRO.to_string(),
            settings: settings(&[("SNC_F300", text("Auto"))]),
            if_version_match: None,
        }))
        .await
        .unwrap();
    create(&env, NAME, &[SUPERMICRO], numa_zones(2.0))
        .await
        .unwrap();
}

#[crate::sqlx_test]
async fn a_baseline_keeps_every_attribute_a_profile_changes(pool: sqlx::PgPool) {
    let env = test_env(pool, BmcBackend::Drivers).await;
    lenovo_with_baseline(&env).await;
    let profile = create(&env, NAME, &[LENOVO], numa_zones(2.0))
        .await
        .unwrap();

    let error = env
        .api
        .update_uefi_settings_baseline(Request::new(rpc::UpdateUefiSettingsBaselineRequest {
            hardware_class: LENOVO.to_string(),
            settings: settings(&[("Processors_HyperThreading", text("Enabled"))]),
            if_version_match: None,
        }))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::FailedPrecondition);
    assert_eq!(
        error.message(),
        "UEFI settings profile 'numa-2-zones' changes Processors_SNC on hardware class \
         'lenovo_thinksystem-sr680a-v3', and release restores the baseline's value; keep \
         Processors_SNC in the baseline, or remove 'lenovo_thinksystem-sr680a-v3' from that \
         profile first"
    );
    env.api
        .update_uefi_settings_baseline(Request::new(rpc::UpdateUefiSettingsBaselineRequest {
            hardware_class: LENOVO.to_string(),
            settings: settings(&[
                ("Processors_SNC", text("SNC2")),
                ("Processors_HyperThreading", text("Enabled")),
            ]),
            if_version_match: None,
        }))
        .await
        .unwrap();

    let error = env
        .api
        .delete_uefi_settings_baseline(Request::new(rpc::DeleteUefiSettingsBaselineRequest {
            hardware_class: LENOVO.to_string(),
            if_version_match: None,
        }))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::FailedPrecondition);
    assert_eq!(
        error.message(),
        "UEFI settings profiles numa-2-zones support hardware class \
         'lenovo_thinksystem-sr680a-v3', and release puts their settings back from this \
         baseline; remove 'lenovo_thinksystem-sr680a-v3' from those profiles first"
    );

    delete(&env, NAME, Some(profile.version)).await.unwrap();
    env.api
        .delete_uefi_settings_baseline(Request::new(rpc::DeleteUefiSettingsBaselineRequest {
            hardware_class: LENOVO.to_string(),
            if_version_match: None,
        }))
        .await
        .unwrap();
}

#[crate::sqlx_test]
async fn a_class_whose_bmc_has_no_bios_driver_refuses_the_profile(pool: sqlx::PgPool) {
    let mut config = get_config();
    config.bmc_backend = BmcBackend::Drivers;
    config.bmc_driver_rules = [serde_json::from_value(serde_json::json!({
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
    explored(&env, "192.0.2.50", LENOVO, Some("Acme"), None).await;
    explored(&env, "192.0.2.60", DELL, Some("Initech"), None).await;

    let error = create(&env, NAME, &[LENOVO], numa_zones(2.0))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::FailedPrecondition);
    assert_eq!(
        error.message(),
        "hardware class 'lenovo_thinksystem-sr680a-v3' has no BIOS driver on BMC 192.0.2.50, so \
         NICo cannot write UEFI settings there; remove 'lenovo_thinksystem-sr680a-v3' from the \
         profile, or add a bmc_driver_rules entry that selects a BIOS driver for it"
    );

    let error = create(&env, NAME, &[DELL], numa_zones(2.0))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::InvalidArgument);
    assert!(
        error
            .message()
            .starts_with("BIOS driver standard of hardware class 'dell-inc_poweredge-r750'"),
        "{error:?}"
    );
}

#[crate::sqlx_test]
async fn a_libredfish_site_does_not_support_profiles(pool: sqlx::PgPool) {
    let env = test_env(pool, BmcBackend::Libredfish).await;
    explored(&env, "192.0.2.10", LENOVO, Some("Lenovo"), None).await;

    for error in [
        create(&env, NAME, &[LENOVO], numa_zones(2.0))
            .await
            .unwrap_err(),
        update(&env, NAME, &[LENOVO], numa_zones(2.0), None)
            .await
            .unwrap_err(),
        delete(&env, NAME, None).await.unwrap_err(),
    ] {
        assert_eq!(error.code(), Code::Unimplemented);
        assert_eq!(
            error.message(),
            "UEFI settings profiles are not supported on this site: it uses the libredfish BMC \
             backend; set bmc_backend = \"drivers\""
        );
    }
    assert!(list(&env, None).await.unwrap().is_empty());
}
