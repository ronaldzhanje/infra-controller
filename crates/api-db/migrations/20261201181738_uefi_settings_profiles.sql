-- SPDX-FileCopyrightText: Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
-- SPDX-License-Identifier: Apache-2.0

CREATE TABLE uefi_settings_profiles (
    name TEXT PRIMARY KEY,
    version VARCHAR(64) NOT NULL,
    hardware_classes TEXT[] NOT NULL,
    settings JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_by VARCHAR(256) NOT NULL,
    CONSTRAINT uefi_settings_profiles_hardware_classes_present CHECK (cardinality(hardware_classes) > 0),
    CONSTRAINT uefi_settings_profiles_settings_object CHECK (jsonb_typeof(settings) = 'object')
);
