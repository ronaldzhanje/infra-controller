// SPDX-FileCopyrightText: Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

//! The UEFI settings an instance holds from allocation until its release
//! completes.

use carbide_uuid::instance::InstanceId;
use model::instance::uefi_settings::{
    InstanceUefiSettings, InstanceUefiSettingsPhase, InstanceUefiSettingsStatus, UefiSettingDrift,
};
use sqlx::PgConnection;
use sqlx::types::Json;

use crate::db_read::DbReader;
use crate::{DatabaseError, DatabaseResult};

/// The UEFI settings one instance holds.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct HeldUefiSettings {
    pub instance_id: InstanceId,
    #[sqlx(json)]
    pub settings: InstanceUefiSettings,
}

/// Stores the settings a new instance holds, with its phase at pending. The
/// settings stay until the instance row is deleted when its release completes.
pub async fn persist(
    txn: &mut PgConnection,
    instance_id: InstanceId,
    settings: &InstanceUefiSettings,
) -> DatabaseResult<()> {
    let query = "UPDATE instances SET uefi_settings = $2, uefi_settings_status = $3
        WHERE id = $1 AND deleted IS NULL AND uefi_settings IS NULL
        RETURNING id";
    let updated: Option<InstanceId> = sqlx::query_scalar(query)
        .bind(instance_id)
        .bind(Json(settings))
        .bind(Json(InstanceUefiSettingsStatus::default()))
        .fetch_optional(&mut *txn)
        .await
        .map_err(|error| DatabaseError::query(query, error))?;
    if updated.is_some() {
        return Ok(());
    }
    Err(DatabaseError::FailedPrecondition(format!(
        "instance {instance_id} does not exist, is being released, or already holds UEFI settings"
    )))
}

/// The settings every instance of `hardware_class` holds, including instances
/// whose release has not completed.
pub async fn held_for_hardware_class(
    db: impl DbReader<'_>,
    hardware_class: &str,
) -> DatabaseResult<Vec<HeldUefiSettings>> {
    let query = "SELECT id AS instance_id, uefi_settings AS settings FROM instances
        WHERE uefi_settings IS NOT NULL AND uefi_settings->>'hardware_class' = $1
        ORDER BY id";
    sqlx::query_as(query)
        .bind(hardware_class)
        .fetch_all(db)
        .await
        .map_err(|error| DatabaseError::query(query, error))
}

/// Records how far NICo got writing the instance's profile, and why it failed.
pub async fn set_phase(
    txn: &mut PgConnection,
    instance_id: InstanceId,
    phase: InstanceUefiSettingsPhase,
    failure: Option<&str>,
) -> DatabaseResult<()> {
    let query = "UPDATE instances
        SET uefi_settings_status = COALESCE(uefi_settings_status, '{}'::jsonb)
            || jsonb_build_object('phase', $2::jsonb, 'failure', $3::text)
        WHERE id = $1 AND uefi_settings IS NOT NULL";
    sqlx::query(query)
        .bind(instance_id)
        .bind(Json(phase))
        .bind(failure)
        .execute(txn)
        .await
        .map_err(|error| DatabaseError::query(query, error))?;
    Ok(())
}

/// Records the settings the host's BMC last reported with values other than
/// the instance's.
pub async fn record_drift(
    txn: &mut PgConnection,
    instance_id: InstanceId,
    drift: &[UefiSettingDrift],
) -> DatabaseResult<()> {
    let query = "UPDATE instances
        SET uefi_settings_status = COALESCE(uefi_settings_status, '{}'::jsonb)
            || jsonb_build_object('drift', $2::jsonb, 'observed_at', now())
        WHERE id = $1 AND uefi_settings IS NOT NULL";
    sqlx::query(query)
        .bind(instance_id)
        .bind(Json(drift))
        .execute(txn)
        .await
        .map_err(|error| DatabaseError::query(query, error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use carbide_uuid::machine::{HostMachineId, MachineId, MachineIdSource, MachineType};
    use config_version::ConfigVersion;
    use model::uefi_settings::{CommonUefiSettings, UefiSettingsDocument};
    use serde_json::json;
    use sqlx::{Connection, PgPool};

    use super::*;
    use crate::TransactionVending as _;

    const CLASS: &str = "lenovo_thinksystem-sr670";

    async fn create_instance(txn: &mut PgConnection, index: u8) -> (InstanceId, HostMachineId) {
        let machine_id: HostMachineId = MachineId::new(
            MachineIdSource::ProductBoardChassisSerial,
            [index; 32],
            MachineType::Host,
        )
        .try_into()
        .unwrap();
        sqlx::query("INSERT INTO machines (id, dpf) VALUES ($1, $2)")
            .bind(machine_id)
            .bind(Json(model::machine::Dpf::default()))
            .execute(&mut *txn)
            .await
            .unwrap();
        let instance_id: InstanceId = uuid::Uuid::from_u128(u128::from(index)).into();
        sqlx::query(
            "INSERT INTO instances (id, machine_id, tenant_org, os_ipxe_script, network_config, nvlink_config)
             VALUES ($1, $2, 'tenant-a', '#!ipxe', '{\"interfaces\": []}', '{\"gpu_configs\": []}')",
        )
        .bind(instance_id)
        .bind(machine_id)
        .execute(txn)
        .await
        .unwrap();
        (instance_id, machine_id)
    }

    fn held(class: &str, snc: &str) -> InstanceUefiSettings {
        InstanceUefiSettings {
            hardware_class: class.to_string(),
            baseline_version: ConfigVersion::initial(),
            baseline: UefiSettingsDocument {
                attributes: BTreeMap::from([("Processors_SNC".to_string(), json!("Disabled"))]),
            },
            profile: "numa-2-zones".to_string(),
            profile_version: ConfigVersion::initial(),
            profile_settings: CommonUefiSettings {
                settings: BTreeMap::from([("numa_zones_per_socket".to_string(), json!(2))]),
            },
            attributes: BTreeMap::from([("Processors_SNC".to_string(), json!(snc))]),
        }
    }

    #[crate::sqlx_test]
    async fn the_migration_adds_the_held_settings_and_their_status(pool: PgPool) {
        let columns: Vec<String> = sqlx::query_scalar(
            "SELECT column_name::text FROM information_schema.columns
             WHERE table_name = 'instances' AND column_name LIKE 'uefi_settings%'
             ORDER BY column_name",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(columns, ["uefi_settings", "uefi_settings_status"]);

        let mut txn = pool.txn_begin().await.unwrap();
        let (instance_id, _) = create_instance(&mut txn, 1).await;
        let refused = sqlx::query("UPDATE instances SET uefi_settings = '[]' WHERE id = $1")
            .bind(instance_id)
            .execute(txn.as_mut())
            .await;
        assert!(refused.is_err(), "held settings must be an object");
    }

    #[crate::sqlx_test]
    async fn an_instance_keeps_the_copy_it_was_allocated_with(pool: PgPool) {
        let mut txn = pool.txn_begin().await.unwrap();
        let (instance_id, _) = create_instance(&mut txn, 1).await;
        let copy = held(CLASS, "SNC2");
        persist(&mut txn, instance_id, &copy).await.unwrap();
        let error = persist(&mut txn, instance_id, &held(CLASS, "SNC4"))
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("already holds UEFI settings"),
            "{error}"
        );
        txn.commit().await.unwrap();

        let stored = crate::instance::find_by_id(&pool, instance_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.uefi_settings.as_ref(), Some(&copy));
        assert_eq!(
            stored.config.uefi_settings_profile.as_deref(),
            Some("numa-2-zones")
        );
        assert_eq!(
            stored.uefi_settings_status,
            InstanceUefiSettingsStatus::default()
        );

        let mut txn = pool.txn_begin().await.unwrap();
        crate::instance::mark_as_deleted(instance_id, &mut txn)
            .await
            .unwrap();
        txn.commit().await.unwrap();
        let released = crate::instance::find_by_id(&pool, instance_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            released.uefi_settings,
            Some(copy),
            "the copy stays until release completes"
        );
    }

    #[crate::sqlx_test]
    async fn held_versions_are_listed_by_hardware_class_until_the_instance_row_is_gone(
        pool: PgPool,
    ) {
        let mut txn = pool.txn_begin().await.unwrap();
        let (first, _) = create_instance(&mut txn, 1).await;
        let (second, _) = create_instance(&mut txn, 2).await;
        let (other_class, _) = create_instance(&mut txn, 3).await;
        let (_without_profile, _) = create_instance(&mut txn, 4).await;
        persist(&mut txn, first, &held(CLASS, "SNC2"))
            .await
            .unwrap();
        persist(&mut txn, second, &held(CLASS, "SNC4"))
            .await
            .unwrap();
        persist(
            &mut txn,
            other_class,
            &held("dell-inc_poweredge-r750", "SNC2"),
        )
        .await
        .unwrap();
        crate::instance::mark_as_deleted(second, &mut txn)
            .await
            .unwrap();
        txn.commit().await.unwrap();

        let listed = held_for_hardware_class(&pool, CLASS).await.unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|held| (
                    held.instance_id,
                    held.settings.attributes["Processors_SNC"].clone()
                ))
                .collect::<Vec<_>>(),
            [(first, json!("SNC2")), (second, json!("SNC4"))]
        );

        let mut txn = pool.txn_begin().await.unwrap();
        sqlx::query("DELETE FROM instances WHERE id = $1")
            .bind(second)
            .execute(txn.as_mut())
            .await
            .unwrap();
        txn.commit().await.unwrap();
        let listed = held_for_hardware_class(&pool, CLASS).await.unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|held| held.instance_id)
                .collect::<Vec<_>>(),
            [first]
        );
    }

    #[crate::sqlx_test]
    async fn phase_and_drift_are_recorded_independently(pool: PgPool) {
        let mut txn = pool.txn_begin().await.unwrap();
        let (instance_id, _) = create_instance(&mut txn, 1).await;
        let (without_profile, _) = create_instance(&mut txn, 2).await;
        persist(&mut txn, instance_id, &held(CLASS, "SNC2"))
            .await
            .unwrap();
        let drift = vec![UefiSettingDrift {
            attribute: "Processors_SNC".to_string(),
            expected: json!("SNC2"),
            actual: Some(json!("Disabled")),
        }];
        record_drift(&mut txn, instance_id, &drift).await.unwrap();
        set_phase(
            &mut txn,
            instance_id,
            InstanceUefiSettingsPhase::Failed,
            Some("the BIOS kept Disabled"),
        )
        .await
        .unwrap();
        set_phase(
            &mut txn,
            without_profile,
            InstanceUefiSettingsPhase::Applied,
            None,
        )
        .await
        .unwrap();
        txn.commit().await.unwrap();

        let status = crate::instance::find_by_id(&pool, instance_id)
            .await
            .unwrap()
            .unwrap()
            .uefi_settings_status;
        assert_eq!(status.phase, InstanceUefiSettingsPhase::Failed);
        assert_eq!(status.failure.as_deref(), Some("the BIOS kept Disabled"));
        assert_eq!(status.drift, drift);
        assert!(status.observed_at.is_some());

        let untouched: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT uefi_settings_status FROM instances WHERE id = $1")
                .bind(without_profile)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(
            untouched.is_none(),
            "an instance without a profile has no status"
        );
    }

    #[crate::sqlx_test]
    async fn held_settings_queries_survive_added_columns(pool: PgPool) {
        let mut connection = pool.acquire().await.unwrap();
        let mut txn = crate::Transaction::begin_inner(&mut connection)
            .await
            .unwrap();
        let (instance_id, _) = create_instance(&mut txn, 1).await;
        persist(&mut txn, instance_id, &held(CLASS, "SNC2"))
            .await
            .unwrap();
        held_for_hardware_class(&mut *txn, CLASS).await.unwrap();
        txn.rollback().await.unwrap();
        assert!(connection.cached_statements_size() > 0);

        let mut migration = pool.txn_begin().await.unwrap();
        sqlx::raw_sql(
            "SET LOCAL lock_timeout = '5s';
             ALTER TABLE instances ADD COLUMN test_added_column text;",
        )
        .execute(&mut *migration)
        .await
        .unwrap();
        migration.commit().await.unwrap();

        let mut txn = crate::Transaction::begin_inner(&mut connection)
            .await
            .unwrap();
        let (instance_id, _) = create_instance(&mut txn, 1).await;
        persist(&mut txn, instance_id, &held(CLASS, "SNC2"))
            .await
            .unwrap();
        assert_eq!(
            held_for_hardware_class(&mut *txn, CLASS)
                .await
                .unwrap()
                .len(),
            1
        );
        txn.rollback().await.unwrap();
    }
}
