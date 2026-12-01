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
use config_version::ConfigVersion;
use model::uefi_settings::{
    CommonUefiSettings, UefiSettingsProfile, validate_profile_hardware_classes,
    validate_profile_name,
};
use sqlx::PgConnection;

use crate::db_read::DbReader;
use crate::{DatabaseError, DatabaseResult};

const KIND: &str = "UEFI settings profile";

fn validated_classes(
    name: &str,
    hardware_classes: &[String],
    settings: &CommonUefiSettings,
) -> DatabaseResult<Vec<String>> {
    validate_profile_name(name)?;
    validate_profile_hardware_classes(hardware_classes)?;
    settings.validate()?;
    let mut sorted = hardware_classes.to_vec();
    sorted.sort();
    Ok(sorted)
}

/// Stores a new profile at the initial version, with its hardware classes sorted.
pub async fn create(
    txn: &mut PgConnection,
    name: &str,
    hardware_classes: &[String],
    settings: &CommonUefiSettings,
    updated_by: &str,
) -> DatabaseResult<UefiSettingsProfile> {
    let hardware_classes = validated_classes(name, hardware_classes, settings)?;

    let query = r#"
        INSERT INTO uefi_settings_profiles (name, version, hardware_classes, settings, updated_by)
        VALUES ($1, $2, $3, $4::jsonb, $5)
        RETURNING name, version, hardware_classes, settings, updated_at, updated_by
    "#;
    sqlx::query_as(query)
        .bind(name)
        .bind(ConfigVersion::initial())
        .bind(&hardware_classes)
        .bind(sqlx::types::Json(settings))
        .bind(updated_by)
        .fetch_one(txn)
        .await
        .map_err(|error| match error {
            sqlx::Error::Database(db_error) if db_error.is_unique_violation() => {
                DatabaseError::AlreadyFoundError {
                    kind: KIND,
                    id: name.to_string(),
                }
            }
            error => DatabaseError::query(query, error),
        })
}

/// The profile called `name`, if any.
pub async fn find(
    db: impl DbReader<'_>,
    name: &str,
) -> DatabaseResult<Option<UefiSettingsProfile>> {
    let query = "SELECT name, version, hardware_classes, settings, updated_at, updated_by
                 FROM uefi_settings_profiles WHERE name = $1";
    sqlx::query_as(query)
        .bind(name)
        .fetch_optional(db)
        .await
        .map_err(|error| DatabaseError::query(query, error))
}

/// The profile called `name`, if any, locked for the transaction.
pub async fn find_for_update(
    txn: &mut PgConnection,
    name: &str,
) -> DatabaseResult<Option<UefiSettingsProfile>> {
    let query = "SELECT name, version, hardware_classes, settings, updated_at, updated_by
                 FROM uefi_settings_profiles WHERE name = $1 FOR UPDATE";
    sqlx::query_as(query)
        .bind(name)
        .fetch_optional(txn)
        .await
        .map_err(|error| DatabaseError::query(query, error))
}

/// Every profile by name, or only those supporting `hardware_class`.
pub async fn list(
    db: impl DbReader<'_>,
    hardware_class: Option<&str>,
) -> DatabaseResult<Vec<UefiSettingsProfile>> {
    let query = "SELECT name, version, hardware_classes, settings, updated_at, updated_by
                 FROM uefi_settings_profiles
                 WHERE $1::text IS NULL OR $1 = ANY(hardware_classes)
                 ORDER BY name";
    sqlx::query_as(query)
        .bind(hardware_class)
        .fetch_all(db)
        .await
        .map_err(|error| DatabaseError::query(query, error))
}

/// Replaces the hardware classes and settings of the profile at `expected_version`.
pub async fn update(
    txn: &mut PgConnection,
    name: &str,
    hardware_classes: &[String],
    settings: &CommonUefiSettings,
    updated_by: &str,
    expected_version: ConfigVersion,
) -> DatabaseResult<UefiSettingsProfile> {
    let hardware_classes = validated_classes(name, hardware_classes, settings)?;

    let query = r#"
        UPDATE uefi_settings_profiles
        SET hardware_classes = $1,
            settings = $2::jsonb,
            version = $3,
            updated_by = $4,
            updated_at = now()
        WHERE name = $5
          AND version = $6
        RETURNING name, version, hardware_classes, settings, updated_at, updated_by
    "#;
    sqlx::query_as(query)
        .bind(&hardware_classes)
        .bind(sqlx::types::Json(settings))
        .bind(expected_version.increment())
        .bind(updated_by)
        .bind(name)
        .bind(expected_version)
        .fetch_one(txn)
        .await
        .map_err(|error| match error {
            sqlx::Error::RowNotFound => {
                DatabaseError::ConcurrentModificationError(KIND, expected_version.to_string())
            }
            error => DatabaseError::query(query, error),
        })
}

/// Deletes the profile at `expected_version`.
pub async fn delete(
    txn: &mut PgConnection,
    name: &str,
    expected_version: ConfigVersion,
) -> DatabaseResult<()> {
    let query = "DELETE FROM uefi_settings_profiles WHERE name = $1 AND version = $2";
    let deleted = sqlx::query(query)
        .bind(name)
        .bind(expected_version)
        .execute(txn)
        .await
        .map_err(|error| DatabaseError::query(query, error))?;

    if deleted.rows_affected() == 0 {
        return Err(DatabaseError::ConcurrentModificationError(
            KIND,
            expected_version.to_string(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod test {
    use chrono::{DateTime, Utc};
    use serde_json::json;
    use sqlx::Connection;

    use super::*;
    use crate::TransactionVending as _;

    const OPERATOR: &str = "external-role/nico-admin";
    const NAME: &str = "numa-4-zones";
    const LENOVO: &str = "lenovo_thinksystem-sr680a-v3";
    const DELL: &str = "dell-inc_poweredge-r750";

    fn settings(settings: serde_json::Value) -> CommonUefiSettings {
        CommonUefiSettings {
            settings: serde_json::from_value(settings).unwrap(),
        }
    }

    fn numa() -> CommonUefiSettings {
        settings(json!({"numa_zones_per_socket": 4}))
    }

    fn classes(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[crate::sqlx_test]
    async fn uefi_settings_profile_queries_survive_added_columns(pool: sqlx::PgPool) {
        let mut api_connection = pool.acquire().await.unwrap();
        let mut txn = crate::Transaction::begin_inner(&mut api_connection)
            .await
            .unwrap();
        exercise_queries(&mut txn).await;
        txn.rollback().await.unwrap();
        assert!(api_connection.cached_statements_size() > 0);

        let mut migration = pool.txn_begin().await.unwrap();
        sqlx::raw_sql(
            "SET LOCAL lock_timeout = '5s';
             ALTER TABLE uefi_settings_profiles ADD COLUMN test_added_column text;",
        )
        .execute(&mut *migration)
        .await
        .unwrap();
        migration.commit().await.unwrap();

        let mut txn = crate::Transaction::begin_inner(&mut api_connection)
            .await
            .unwrap();
        let updated = exercise_queries(&mut txn).await;
        txn.commit().await.unwrap();

        let stored = find(&mut *api_connection, &updated.name)
            .await
            .unwrap()
            .unwrap();
        assert_profile(&stored, &updated);
    }

    async fn exercise_queries(txn: &mut PgConnection) -> UefiSettingsProfile {
        let transaction_time: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
            .fetch_one(&mut *txn)
            .await
            .unwrap();
        let created = create(txn, NAME, &classes(&[LENOVO, DELL]), &numa(), OPERATOR)
            .await
            .unwrap();
        let expected = UefiSettingsProfile {
            name: NAME.to_string(),
            version: created.version,
            hardware_classes: classes(&[DELL, LENOVO]),
            settings: numa(),
            updated_at: transaction_time,
            updated_by: OPERATOR.to_string(),
        };
        assert_eq!(
            created.version.version_nr(),
            ConfigVersion::initial().version_nr()
        );
        assert_profile(&created, &expected);
        assert_profile(&find(&mut *txn, NAME).await.unwrap().unwrap(), &expected);
        assert_profile(
            &find_for_update(txn, NAME).await.unwrap().unwrap(),
            &expected,
        );
        let listed = list(&mut *txn, None).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_profile(&listed[0], &expected);
        assert_eq!(list(&mut *txn, Some(DELL)).await.unwrap().len(), 1);

        let replacement = settings(json!({"numa_zones_per_socket": 2, "grace_egm": false}));
        let updated = update(
            txn,
            NAME,
            &classes(&[LENOVO]),
            &replacement,
            "external-role/profile-editor",
            expected.version,
        )
        .await
        .unwrap();
        assert_eq!(
            updated.version.version_nr(),
            expected.version.increment().version_nr()
        );
        assert_profile(
            &updated,
            &UefiSettingsProfile {
                name: NAME.to_string(),
                version: updated.version,
                hardware_classes: classes(&[LENOVO]),
                settings: replacement,
                updated_at: transaction_time,
                updated_by: "external-role/profile-editor".to_string(),
            },
        );
        assert!(list(&mut *txn, Some(DELL)).await.unwrap().is_empty());
        updated
    }

    fn assert_profile(actual: &UefiSettingsProfile, expected: &UefiSettingsProfile) {
        assert_eq!(actual.name, expected.name);
        assert_eq!(actual.version, expected.version);
        assert_eq!(actual.hardware_classes, expected.hardware_classes);
        assert_eq!(actual.settings, expected.settings);
        assert_eq!(actual.updated_at, expected.updated_at);
        assert_eq!(actual.updated_by, expected.updated_by);
    }

    #[crate::sqlx_test]
    async fn list_filters_by_hardware_class_in_name_order(pool: sqlx::PgPool) {
        let mut txn = pool.txn_begin().await.unwrap();
        for (name, supported) in [
            ("numa-4-zones", classes(&[LENOVO])),
            ("egm-off", classes(&[DELL, LENOVO])),
            ("numa-2-zones", classes(&[DELL])),
        ] {
            create(&mut txn, name, &supported, &numa(), OPERATOR)
                .await
                .unwrap();
        }

        let names = |profiles: Vec<UefiSettingsProfile>| -> Vec<String> {
            profiles.into_iter().map(|profile| profile.name).collect()
        };
        assert_eq!(
            names(list(&mut *txn, None).await.unwrap()),
            ["egm-off", "numa-2-zones", "numa-4-zones"]
        );
        assert_eq!(
            names(list(&mut *txn, Some(LENOVO)).await.unwrap()),
            ["egm-off", "numa-4-zones"]
        );
        assert!(
            list(&mut *txn, Some("hpe_proliant-dl385"))
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[crate::sqlx_test]
    async fn a_name_holds_one_profile(pool: sqlx::PgPool) {
        let mut txn = pool.txn_begin().await.unwrap();
        create(&mut txn, NAME, &classes(&[LENOVO]), &numa(), OPERATOR)
            .await
            .unwrap();

        let error = create(&mut txn, NAME, &classes(&[DELL]), &numa(), OPERATOR)
            .await
            .expect_err("a second profile with one name is refused");

        assert!(
            matches!(error, DatabaseError::AlreadyFoundError { .. }),
            "{error:?}"
        );
    }

    #[crate::sqlx_test]
    async fn an_invalid_profile_is_never_stored(pool: sqlx::PgPool) {
        let mut txn = pool.txn_begin().await.unwrap();

        for (name, supported, settings) in [
            ("Bad Name", classes(&[LENOVO]), numa()),
            (NAME, classes(&[]), numa()),
            (NAME, classes(&["any"]), numa()),
            (NAME, classes(&[LENOVO, LENOVO]), numa()),
            (
                NAME,
                classes(&[LENOVO]),
                settings(json!({"numa_zones_per_socket": 0.5})),
            ),
            (NAME, classes(&[LENOVO]), settings(json!({}))),
        ] {
            let error = create(&mut txn, name, &supported, &settings, OPERATOR)
                .await
                .expect_err("an invalid profile is refused");
            assert!(
                matches!(error, DatabaseError::InvalidConfiguration(_)),
                "{error:?}"
            );
        }
        assert!(list(&mut *txn, None).await.unwrap().is_empty());
    }

    #[crate::sqlx_test]
    async fn update_refuses_a_stale_version(pool: sqlx::PgPool) {
        let mut txn = pool.txn_begin().await.unwrap();
        let created = create(&mut txn, NAME, &classes(&[LENOVO]), &numa(), OPERATOR)
            .await
            .unwrap();
        let replacement = settings(json!({"numa_zones_per_socket": 2}));
        update(
            &mut txn,
            NAME,
            &classes(&[LENOVO]),
            &replacement,
            OPERATOR,
            created.version,
        )
        .await
        .unwrap();

        let error = update(
            &mut txn,
            NAME,
            &classes(&[DELL]),
            &numa(),
            OPERATOR,
            created.version,
        )
        .await
        .expect_err("a stale version is refused");

        assert!(
            matches!(error, DatabaseError::ConcurrentModificationError(..)),
            "{error:?}"
        );
        let stored = find(&mut *txn, NAME).await.unwrap().unwrap();
        assert_eq!(stored.settings, replacement);
        assert_eq!(stored.hardware_classes, classes(&[LENOVO]));
    }

    #[crate::sqlx_test]
    async fn delete_refuses_a_stale_version_and_removes_the_current_one(pool: sqlx::PgPool) {
        let mut txn = pool.txn_begin().await.unwrap();
        let created = create(&mut txn, NAME, &classes(&[LENOVO]), &numa(), OPERATOR)
            .await
            .unwrap();
        let updated = update(
            &mut txn,
            NAME,
            &classes(&[LENOVO]),
            &numa(),
            OPERATOR,
            created.version,
        )
        .await
        .unwrap();

        let error = delete(&mut txn, NAME, created.version)
            .await
            .expect_err("a stale version is refused");
        assert!(
            matches!(error, DatabaseError::ConcurrentModificationError(..)),
            "{error:?}"
        );
        assert!(find(&mut *txn, NAME).await.unwrap().is_some());

        delete(&mut txn, NAME, updated.version).await.unwrap();
        assert!(find(&mut *txn, NAME).await.unwrap().is_none());
    }
}
