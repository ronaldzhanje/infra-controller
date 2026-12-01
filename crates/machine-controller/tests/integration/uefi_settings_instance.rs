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
use std::sync::Arc;

use bmc_mock::CombinedServer;
use bmc_mock::injection::{Action, InjectionStore, Rule, RuleId, Selector};
use bmc_mock::test_support::serve_https;
use carbide_test_harness::prelude::*;
use carbide_test_harness::test_support::fixture_config::FixtureDefault as _;
use carbide_uuid::instance::InstanceId;
use config_version::ConfigVersion;
use health_report::HealthReport;
use model::instance::NewInstance;
use model::instance::config::InstanceConfig;
use model::instance::config::tenant_config::TenantConfig;
use model::instance::uefi_settings::{
    InstanceUefiSettings, InstanceUefiSettingsPhase, InstanceUefiSettingsStatus, UefiSettingDrift,
};
use model::machine::{
    FailureCause, HostPlatformConfigurationState, InstanceState, ManagedHostState,
};
use model::metadata::Metadata;
use model::os::{InlineIpxe, OperatingSystem, OperatingSystemVariant};
use model::test_support::ManagedHostConfig;
use model::uefi_settings::{CommonUefiSettings, UefiSettingsDocument};
use serde_json::{Map, Value, json};

use crate::env::Env;
use crate::uefi_settings_baseline::{
    CLASS, Writes, driver_connector, lenovo_xcc, record_lenovo_endpoint,
};

const BIOS: &str = "/redfish/v1/Systems/1/Bios";
const BIOS_PENDING: &str = "/redfish/v1/Systems/1/Bios/Pending";
const PROFILE: &str = "numa-2-zones";

struct Fixture {
    env: Env,
    host: TestManagedHost,
    instance_id: InstanceId,
    writes: Writes,
    injection: Arc<InjectionStore>,
    _bmc: CombinedServer,
}

fn document(attributes: Value) -> UefiSettingsDocument {
    UefiSettingsDocument {
        attributes: serde_json::from_value(attributes).unwrap(),
    }
}

fn baseline() -> UefiSettingsDocument {
    document(json!({
        "Processors_SNC": "Disabled",
        "OperatingModes_ChooseOperatingMode": "MaximumPerformance",
    }))
}

fn held() -> InstanceUefiSettings {
    InstanceUefiSettings {
        hardware_class: CLASS.to_string(),
        baseline_version: ConfigVersion::initial(),
        baseline: baseline(),
        profile: PROFILE.to_string(),
        profile_version: ConfigVersion::initial(),
        profile_settings: CommonUefiSettings {
            settings: BTreeMap::from([("numa_zones_per_socket".to_string(), json!(2))]),
        },
        attributes: BTreeMap::from([("Processors_SNC".to_string(), json!("SNC2"))]),
    }
}

fn bios_has(injection: &InjectionStore, attributes: Value) {
    reports(injection, BIOS, attributes.clone());
    reports(injection, BIOS_PENDING, attributes);
}

fn reports(injection: &InjectionStore, path: &str, attributes: Value) {
    injection.upsert(Rule {
        id: RuleId::from(path),
        selector: Selector::Path {
            method: Some("GET".to_string()),
            glob: path.to_string(),
        },
        action: Action::JsonMerge(json!({ "Attributes": attributes })),
        remaining: None,
    });
}

fn written(writes: &Writes) -> Map<String, Value> {
    writes
        .lock()
        .unwrap()
        .iter()
        .filter_map(|body| body["Attributes"].as_object().cloned())
        .flatten()
        .collect()
}

async fn create_instance(env: &Env, host: &TestManagedHost) -> InstanceId {
    let instance_id = InstanceId::new();
    let config = InstanceConfig {
        tenant: TenantConfig {
            tenant_organization_id: "uefi-test".to_string().try_into().unwrap(),
            tenant_keyset_ids: Vec::new(),
            hostname: None,
        },
        os: OperatingSystem {
            user_data: None,
            variant: OperatingSystemVariant::Ipxe(InlineIpxe {
                ipxe_script: "#!ipxe".to_string(),
            }),
            phone_home_enabled: false,
            run_provisioning_instructions_on_every_boot: false,
        },
        network: Default::default(),
        infiniband: Default::default(),
        network_security_group_id: None,
        extension_services: Default::default(),
        nvlink: Default::default(),
        spxconfig: Default::default(),
        power_profile: None,
        uefi_settings_profile: None,
    };
    let version = ConfigVersion::initial();
    let mut txn = env.test_harness.db_txn().await;
    db::instance::batch_persist(
        vec![NewInstance {
            instance_id,
            machine_id: host.host.id,
            instance_type_id: None,
            config: &config,
            metadata: Metadata::default(),
            config_version: version,
            network_config_version: version,
            ib_config_version: version,
            extension_services_config_version: version,
            nvlink_config_version: version,
            spx_config_version: version,
        }],
        txn.as_mut(),
    )
    .await
    .unwrap();
    db::instance::uefi_settings::persist(txn.as_mut(), instance_id, &held())
        .await
        .unwrap();
    txn.commit().await.unwrap();
    instance_id
}

async fn fixture(pool: PgPool, name: &str, phase: InstanceUefiSettingsPhase) -> Fixture {
    let writes = Writes::default();
    let injection = Arc::new(InjectionStore::new());
    let (bmc, url) = serve_https(name, lenovo_xcc(writes.clone(), injection.clone()));
    let env = Env::builder(pool)
        .with_bmc_connector(driver_connector(url.port().unwrap()))
        .configure_runtime(|config| {
            config
                .machine_state_controller
                .polling_bios_setup_stuck_threshold = chrono::Duration::zero();
        })
        .build()
        .await;

    let domain = env.test_harness.test_domain().await;
    let network = env.test_harness.network_controller();
    let underlay = network.create_underlay_segment(&domain).await;
    network.create_admin_segment(&domain).await;
    let explorer = env.test_harness.default_test_site_explorer();
    let host = env
        .test_harness
        .managed_host_builder(&explorer, underlay)
        .with_config(ManagedHostConfig {
            vendor: Some(bmc_vendor::BMCVendor::Lenovo),
            ..ManagedHostConfig::default()
        })
        .with_dpu_network_status_reported()
        .build()
        .await
        .0;
    let machine = host.host.machine().await;
    record_lenovo_endpoint(&env, machine.status.bmc_info.ip.unwrap()).await;
    host.insert_empty_host_health_report(format!(
        "{}health",
        model::machine::health_override::HARDWARE_HEALTH_OVERRIDE_PREFIX
    ))
    .await;

    let mut txn = env.test_harness.db_txn().await;
    db::uefi_settings_baseline::create(txn.as_mut(), CLASS, &baseline(), "test")
        .await
        .unwrap();
    sqlx::query("UPDATE machines SET host_profile = $2 WHERE id = $1")
        .bind(host.host.id)
        .bind(sqlx::types::Json(json!({"disable_lockdown": true})))
        .execute(txn.as_mut())
        .await
        .unwrap();
    txn.commit().await.unwrap();

    let instance_id = create_instance(&env, &host).await;
    let mut txn = env.test_harness.db_txn().await;
    db::instance::uefi_settings::set_phase(txn.as_mut(), instance_id, phase, None)
        .await
        .unwrap();
    txn.commit().await.unwrap();

    Fixture {
        env,
        host,
        instance_id,
        writes,
        injection,
        _bmc: bmc,
    }
}

impl Fixture {
    async fn state(&self) -> ManagedHostState {
        self.host.host.machine().await.state.value
    }

    async fn status(&self) -> InstanceUefiSettingsStatus {
        db::instance::find_by_id(
            &self.env.test_harness.api().database_connection,
            self.instance_id,
        )
        .await
        .unwrap()
        .unwrap()
        .uefi_settings_status
    }

    async fn uefi_alert(&self) -> Option<String> {
        self.host
            .host
            .machine()
            .await
            .health_reports
            .merges
            .get(HealthReport::UEFI_SETTINGS_SOURCE)
            .and_then(|report| report.alerts.first())
            .map(|alert| alert.message.clone())
    }

    async fn dpus_report(&self) {
        let mut txn = self.env.test_harness.db_txn().await;
        for dpu in &self.host.dpus {
            sqlx::query(
                "UPDATE machines SET network_status_observation =
                    jsonb_set(network_status_observation, '{observed_at}', to_jsonb(now()))
                 WHERE id = $1",
            )
            .bind(dpu.id)
            .execute(txn.as_mut())
            .await
            .unwrap();
        }
        txn.commit().await.unwrap();
    }

    async fn assigned(&mut self, instance_state: InstanceState) {
        self.host
            .advance_state(ManagedHostState::Assigned { instance_state })
            .await;
        self.dpus_report().await;
        self.writes.lock().unwrap().clear();
        self.step().await;
    }

    async fn step(&mut self) {
        self.env.run_single_iteration().await;
    }
}

async fn change_baseline(txn: &mut sqlx::PgConnection) {
    let current = db::uefi_settings_baseline::find_for_update(txn, CLASS)
        .await
        .unwrap()
        .expect("the class has a baseline");
    db::uefi_settings_baseline::update(
        txn,
        CLASS,
        &document(json!({
            "Processors_SNC": "Disabled",
            "OperatingModes_ChooseOperatingMode": "Efficiency_FavorPerformance",
        })),
        "test",
        current.version,
    )
    .await
    .unwrap();
}

fn platform(platform_config_state: HostPlatformConfigurationState) -> InstanceState {
    InstanceState::HostPlatformConfiguration {
        platform_config_state,
    }
}

fn configure_bios() -> InstanceState {
    platform(HostPlatformConfigurationState::ConfigureBios {
        bios_config_info: None,
        retry_count: 0,
    })
}

#[sqlx_test]
async fn the_profile_is_written_before_handover(pool: PgPool) {
    let mut fixture = fixture(
        pool,
        "uefi-profile-apply",
        InstanceUefiSettingsPhase::Pending,
    )
    .await;

    fixture
        .assigned(InstanceState::WaitingForRebootToReady)
        .await;
    assert_eq!(
        fixture.state().await,
        ManagedHostState::Assigned {
            instance_state: platform(HostPlatformConfigurationState::UnlockHost {
                unlock_host_state: Default::default(),
            }),
        },
        "the host goes through NICo's own reboots before the tenant's"
    );
    assert_eq!(
        fixture.status().await.phase,
        InstanceUefiSettingsPhase::Applying
    );
    assert!(written(&fixture.writes).is_empty());

    fixture.assigned(configure_bios()).await;
    let written = written(&fixture.writes);
    assert_eq!(written.get("Processors_SNC"), Some(&json!("SNC2")));
    assert_eq!(
        written.get("OperatingModes_ChooseOperatingMode"),
        Some(&json!("MaximumPerformance"))
    );

    bios_has(&fixture.injection, json!({"Processors_SNC": "SNC2"}));
    fixture
        .assigned(platform(HostPlatformConfigurationState::LockHost))
        .await;
    assert_eq!(
        fixture.state().await,
        ManagedHostState::Assigned {
            instance_state: InstanceState::WaitingForRebootToReady,
        }
    );
    assert_eq!(
        fixture.status().await.phase,
        InstanceUefiSettingsPhase::Applied
    );

    fixture.step().await;
    assert_eq!(
        fixture.state().await,
        ManagedHostState::Assigned {
            instance_state: InstanceState::Ready,
        }
    );
}

#[sqlx_test]
async fn a_host_that_already_has_the_profile_is_not_written(pool: PgPool) {
    let mut fixture = fixture(
        pool,
        "uefi-profile-match",
        InstanceUefiSettingsPhase::Pending,
    )
    .await;
    bios_has(
        &fixture.injection,
        json!({
            "Processors_SNC": "SNC2",
            "OperatingModes_ChooseOperatingMode": "MaximumPerformance",
        }),
    );

    fixture
        .assigned(InstanceState::WaitingForRebootToReady)
        .await;

    assert_eq!(
        fixture.state().await,
        ManagedHostState::Assigned {
            instance_state: InstanceState::Ready,
        }
    );
    assert_eq!(
        fixture.status().await.phase,
        InstanceUefiSettingsPhase::Applied
    );
    assert!(written(&fixture.writes).is_empty());
}

#[sqlx_test]
async fn a_running_instance_shows_drift_and_nothing_is_written(pool: PgPool) {
    let mut fixture = fixture(
        pool,
        "uefi-profile-drift",
        InstanceUefiSettingsPhase::Applied,
    )
    .await;
    bios_has(
        &fixture.injection,
        json!({"OperatingModes_ChooseOperatingMode": "MaximumPerformance"}),
    );

    fixture
        .assigned(platform(HostPlatformConfigurationState::CheckHostConfig))
        .await;

    let alert = fixture
        .uefi_alert()
        .await
        .expect("the drift raises an alert");
    assert!(
        alert.starts_with(&format!("UEFI settings profile {PROFILE} ")),
        "{alert}"
    );
    assert!(
        alert.contains(r#"Processors_SNC expected "SNC2", BMC reports "Disabled""#),
        "{alert}"
    );
    assert_eq!(
        fixture.status().await.drift,
        [UefiSettingDrift {
            attribute: "Processors_SNC".to_string(),
            expected: json!("SNC2"),
            actual: Some(json!("Disabled")),
        }]
    );
    assert!(written(&fixture.writes).is_empty());

    fixture.assigned(configure_bios()).await;
    let written = written(&fixture.writes);
    assert!(
        !written.contains_key("Processors_SNC")
            && !written.contains_key("OperatingModes_ChooseOperatingMode"),
        "a tenant's host gets the drivers' fixed settings only: {written:?}"
    );
    assert_eq!(
        written.get("BootModes_InfiniteBootRetry"),
        Some(&json!("Enabled"))
    );
}

#[sqlx_test]
async fn a_later_baseline_change_is_not_drift_on_a_running_instance(pool: PgPool) {
    let mut fixture = fixture(
        pool,
        "uefi-profile-later-baseline",
        InstanceUefiSettingsPhase::Applied,
    )
    .await;
    bios_has(
        &fixture.injection,
        json!({
            "Processors_SNC": "SNC2",
            "OperatingModes_ChooseOperatingMode": "MaximumPerformance",
        }),
    );
    let mut txn = fixture.env.test_harness.db_txn().await;
    change_baseline(txn.as_mut()).await;
    txn.commit().await.unwrap();

    fixture
        .assigned(platform(HostPlatformConfigurationState::CheckHostConfig))
        .await;

    assert_eq!(fixture.uefi_alert().await, None);
    assert!(fixture.status().await.drift.is_empty());
}

#[sqlx_test]
async fn release_writes_the_current_baseline_back(pool: PgPool) {
    let mut fixture = fixture(
        pool,
        "uefi-profile-release",
        InstanceUefiSettingsPhase::Applied,
    )
    .await;
    bios_has(
        &fixture.injection,
        json!({
            "Processors_SNC": "SNC2",
            "OperatingModes_ChooseOperatingMode": "MaximumPerformance",
        }),
    );
    let mut txn = fixture.env.test_harness.db_txn().await;
    change_baseline(txn.as_mut()).await;
    db::instance::mark_as_deleted(fixture.instance_id, txn.as_mut())
        .await
        .unwrap();
    txn.commit().await.unwrap();

    fixture.assigned(configure_bios()).await;

    let written = written(&fixture.writes);
    assert_eq!(written.get("Processors_SNC"), Some(&json!("Disabled")));
    assert_eq!(
        written.get("OperatingModes_ChooseOperatingMode"),
        Some(&json!("Efficiency_FavorPerformance")),
        "release writes the baseline as it is now, not the copy"
    );
}

#[sqlx_test]
async fn a_profile_the_bios_lacks_fails_the_instance(pool: PgPool) {
    let mut fixture = fixture(
        pool,
        "uefi-profile-unreported",
        InstanceUefiSettingsPhase::Pending,
    )
    .await;
    bios_has(&fixture.injection, json!({"Processors_SNC": null}));

    fixture
        .assigned(InstanceState::WaitingForRebootToReady)
        .await;

    let ManagedHostState::Assigned {
        instance_state:
            InstanceState::Failed {
                details,
                machine_id,
            },
    } = fixture.state().await
    else {
        panic!("the instance fails");
    };
    assert_eq!(machine_id, fixture.host.host.id.into());
    let FailureCause::BiosSetupFailed { err } = details.cause else {
        panic!("a BIOS setup failure");
    };
    assert!(
        err.contains("sets Processors_SNC, which the BIOS of machine"),
        "{err}"
    );
    let status = fixture.status().await;
    assert_eq!(status.phase, InstanceUefiSettingsPhase::Failed);
    assert_eq!(status.failure.as_deref(), Some(err.as_str()));
    assert!(written(&fixture.writes).is_empty());
}

#[sqlx_test]
async fn a_profile_that_does_not_take_fails_the_instance_and_clears_what_was_staged(pool: PgPool) {
    let mut fixture = fixture(
        pool,
        "uefi-profile-exhausted",
        InstanceUefiSettingsPhase::Applying,
    )
    .await;
    reports(
        &fixture.injection,
        BIOS_PENDING,
        json!({"Processors_SNC": "SNC2"}),
    );
    let max_retries = fixture
        .env
        .test_harness
        .api()
        .runtime_config
        .machine_state_controller
        .max_bios_config_retries;

    fixture
        .assigned(platform(HostPlatformConfigurationState::PollingBiosSetup {
            retry_count: max_retries,
        }))
        .await;

    let ManagedHostState::Assigned {
        instance_state: InstanceState::Failed { details, .. },
    } = fixture.state().await
    else {
        panic!("the instance fails");
    };
    let FailureCause::BiosSetupFailed { err } = details.cause else {
        panic!("a BIOS setup failure");
    };
    assert!(
        err.contains(r#"Processors_SNC expected "SNC2", BMC reports "Disabled""#),
        "the failure names the profile setting that never took: {err}"
    );
    let status = fixture.status().await;
    assert_eq!(status.phase, InstanceUefiSettingsPhase::Failed);
    assert_eq!(status.failure.as_deref(), Some(err.as_str()));
    assert_eq!(
        written(&fixture.writes).get("Processors_SNC"),
        Some(&json!("Disabled")),
        "the staged profile value is put back"
    );

    fixture.step().await;
    assert!(
        matches!(
            fixture.state().await,
            ManagedHostState::Assigned {
                instance_state: InstanceState::Failed { .. },
            }
        ),
        "the instance stays failed until it is released"
    );

    let mut txn = fixture.env.test_harness.db_txn().await;
    db::instance::mark_as_deleted(fixture.instance_id, txn.as_mut())
        .await
        .unwrap();
    txn.commit().await.unwrap();
    fixture.step().await;
    assert!(
        matches!(
            fixture.state().await,
            ManagedHostState::Assigned {
                instance_state: InstanceState::HostPlatformConfiguration {
                    platform_config_state: HostPlatformConfigurationState::FactoryResetBmc { .. },
                },
            }
        ),
        "release goes through the flow that writes the current baseline back"
    );
}

#[sqlx_test]
async fn a_profile_value_the_bmc_refuses_fails_the_instance_after_the_passes(pool: PgPool) {
    let mut fixture = fixture(
        pool,
        "uefi-profile-refused",
        InstanceUefiSettingsPhase::Applying,
    )
    .await;
    fixture.injection.upsert(Rule {
        id: RuleId::from("refuse-bios-writes"),
        selector: Selector::Path {
            method: Some("PATCH".to_string()),
            glob: BIOS_PENDING.to_string(),
        },
        action: Action::Status(400),
        remaining: None,
    });

    fixture.assigned(configure_bios()).await;
    assert_eq!(
        fixture.state().await,
        ManagedHostState::Assigned {
            instance_state: platform(HostPlatformConfigurationState::ConfigureBios {
                bios_config_info: None,
                retry_count: 1,
            }),
        },
        "a refused write is another pass, not a restart"
    );

    let max_retries = fixture
        .env
        .test_harness
        .api()
        .runtime_config
        .machine_state_controller
        .max_bios_config_retries;
    fixture
        .assigned(platform(HostPlatformConfigurationState::ConfigureBios {
            bios_config_info: None,
            retry_count: max_retries,
        }))
        .await;

    let ManagedHostState::Assigned {
        instance_state: InstanceState::Failed { details, .. },
    } = fixture.state().await
    else {
        panic!("the instance fails");
    };
    let FailureCause::BiosSetupFailed { err } = details.cause else {
        panic!("a BIOS setup failure");
    };
    assert!(
        err.starts_with(&format!("UEFI settings profile {PROFILE} ")),
        "{err}"
    );
    assert!(
        err.contains(&format!(
            " could not be written after {} passes: the BMC refused Processors_SNC = \"SNC2\": ",
            max_retries + 1
        )),
        "{err}"
    );
    assert!(err.contains("HTTP status 400"), "{err}");
    let status = fixture.status().await;
    assert_eq!(status.phase, InstanceUefiSettingsPhase::Failed);
    assert_eq!(status.failure.as_deref(), Some(err.as_str()));
}
