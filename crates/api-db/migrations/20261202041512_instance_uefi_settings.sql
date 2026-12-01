-- SPDX-FileCopyrightText: Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
-- SPDX-License-Identifier: Apache-2.0

ALTER TABLE instances
    ADD COLUMN uefi_settings JSONB,
    ADD COLUMN uefi_settings_status JSONB,
    ADD CONSTRAINT instances_uefi_settings_object
        CHECK (uefi_settings IS NULL OR jsonb_typeof(uefi_settings) = 'object'),
    ADD CONSTRAINT instances_uefi_settings_status_object
        CHECK (uefi_settings_status IS NULL OR jsonb_typeof(uefi_settings_status) = 'object');

CREATE INDEX instances_uefi_settings_hardware_class
    ON instances ((uefi_settings->>'hardware_class'))
    WHERE uefi_settings IS NOT NULL;
