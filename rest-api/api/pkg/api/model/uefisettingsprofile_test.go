// SPDX-FileCopyrightText: Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

package model

import (
	"encoding/json"
	"fmt"
	"strings"
	"testing"
	"time"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
	"google.golang.org/protobuf/types/known/structpb"
	"google.golang.org/protobuf/types/known/timestamppb"

	cutil "github.com/NVIDIA/infra-controller/rest-api/common/pkg/util"
	cdbm "github.com/NVIDIA/infra-controller/rest-api/db/pkg/db/model"
	corev1 "github.com/NVIDIA/infra-controller/rest-api/proto/core/gen/v1"
)

const testUefiSettingsProfileName = "numa-two-zones"

func TestValidateUefiSettingsProfileName(t *testing.T) {
	cases := []struct {
		name        string
		profileName string
		wantError   string
	}{
		{name: "letters, digits and dashes", profileName: testUefiSettingsProfileName},
		{name: "one character", profileName: "a"},
		{name: "longest", profileName: strings.Repeat("a", maxUefiSettingsProfileNameBytes)},
		{name: "missing", profileName: "", wantError: "name: a value is required"},
		{name: "too long", profileName: strings.Repeat("a", maxUefiSettingsProfileNameBytes+1), wantError: "name: the length must be between 1 and 63"},
		{name: "uppercase", profileName: "Numa", wantError: "name: must be lowercase letters, digits and '-'"},
		{name: "leading dash", profileName: "-numa", wantError: "name: must be lowercase letters, digits and '-'"},
		{name: "trailing dash", profileName: "numa-", wantError: "name: must be lowercase letters, digits and '-'"},
		{name: "underscore", profileName: "numa_two", wantError: "name: must be lowercase letters, digits and '-'"},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			err := ValidateUefiSettingsProfileName(tc.profileName)
			if tc.wantError != "" {
				require.ErrorContains(t, err, tc.wantError)
				return
			}
			require.NoError(t, err)
		})
	}
}

func TestAPIUefiSettingsHardwareClasses_Validate(t *testing.T) {
	tooMany := make(APIUefiSettingsHardwareClasses, 0, maxUefiSettingsProfileHardwareClasses+1)
	for i := range maxUefiSettingsProfileHardwareClasses + 1 {
		tooMany = append(tooMany, fmt.Sprintf("vendor_model-%d", i))
	}
	cases := []struct {
		name            string
		hardwareClasses APIUefiSettingsHardwareClasses
		wantError       string
	}{
		{name: "one class", hardwareClasses: APIUefiSettingsHardwareClasses{testUefiSettingsHardwareClass}},
		{name: "two classes", hardwareClasses: APIUefiSettingsHardwareClasses{testUefiSettingsHardwareClass, "dell-inc_poweredge-r750"}},
		{name: "most classes", hardwareClasses: tooMany[:maxUefiSettingsProfileHardwareClasses]},
		{name: "missing", hardwareClasses: nil, wantError: "a value is required"},
		{name: "empty", hardwareClasses: APIUefiSettingsHardwareClasses{}, wantError: "a value is required"},
		{name: "too many", hardwareClasses: tooMany, wantError: "the length must be between 1 and 64"},
		{name: "invalid class", hardwareClasses: APIUefiSettingsHardwareClasses{testUefiSettingsHardwareClass, "any"}, wantError: "1: must be <manufacturer>_<model>"},
		{name: "empty class", hardwareClasses: APIUefiSettingsHardwareClasses{""}, wantError: "0: a value is required"},
		{name: "listed twice", hardwareClasses: APIUefiSettingsHardwareClasses{testUefiSettingsHardwareClass, testUefiSettingsHardwareClass}, wantError: `hardware class "lenovo_thinksystem-sr675-v3" is listed more than once`},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			err := tc.hardwareClasses.Validate()
			if tc.wantError != "" {
				require.ErrorContains(t, err, tc.wantError)
				return
			}
			require.NoError(t, err)
		})
	}
}

func TestAPIUefiSettingsProfileCreateRequest_Validate(t *testing.T) {
	cases := []struct {
		name      string
		body      string
		wantError string
	}{
		{
			name: "valid",
			body: `{"siteId":"` + testUefiSettingsSiteID + `","name":"` + testUefiSettingsProfileName + `","hardwareClasses":["` + testUefiSettingsHardwareClass + `","dell-inc_poweredge-r750"],"settings":{"numa_zones_per_socket":2,"grace_egm":true}}`,
		},
		{
			name:      "missing site",
			body:      `{"name":"` + testUefiSettingsProfileName + `","hardwareClasses":["` + testUefiSettingsHardwareClass + `"],"settings":{"grace_egm":true}}`,
			wantError: "siteId: a value is required",
		},
		{
			name:      "invalid name",
			body:      `{"siteId":"` + testUefiSettingsSiteID + `","name":"Two Zones","hardwareClasses":["` + testUefiSettingsHardwareClass + `"],"settings":{"grace_egm":true}}`,
			wantError: "name: must be lowercase letters, digits and '-'",
		},
		{
			name:      "missing hardware classes",
			body:      `{"siteId":"` + testUefiSettingsSiteID + `","name":"` + testUefiSettingsProfileName + `","settings":{"grace_egm":true}}`,
			wantError: "hardwareClasses: a value is required",
		},
		{
			name:      "repeated hardware class",
			body:      `{"siteId":"` + testUefiSettingsSiteID + `","name":"` + testUefiSettingsProfileName + `","hardwareClasses":["` + testUefiSettingsHardwareClass + `","` + testUefiSettingsHardwareClass + `"],"settings":{"grace_egm":true}}`,
			wantError: "hardwareClasses: hardware class",
		},
		{
			name:      "missing settings",
			body:      `{"siteId":"` + testUefiSettingsSiteID + `","name":"` + testUefiSettingsProfileName + `","hardwareClasses":["` + testUefiSettingsHardwareClass + `"]}`,
			wantError: "settings: a value is required",
		},
		{
			name:      "fractional setting",
			body:      `{"siteId":"` + testUefiSettingsSiteID + `","name":"` + testUefiSettingsProfileName + `","hardwareClasses":["` + testUefiSettingsHardwareClass + `"],"settings":{"numa_zones_per_socket":1.5}}`,
			wantError: "settings: (numa_zones_per_socket: number must be an integer",
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			var req APIUefiSettingsProfileCreateRequest
			require.NoError(t, json.Unmarshal([]byte(tc.body), &req))
			err := req.Validate()
			if tc.wantError != "" {
				require.ErrorContains(t, err, tc.wantError)
				return
			}
			require.NoError(t, err)
			protoReq := req.ToProto()
			assert.Equal(t, testUefiSettingsProfileName, protoReq.GetName())
			assert.Equal(t, []string{testUefiSettingsHardwareClass, "dell-inc_poweredge-r750"}, protoReq.GetHardwareClasses())
			assert.Equal(t, float64(2), protoReq.GetSettings()["numa_zones_per_socket"].GetNumberValue())
			assert.True(t, protoReq.GetSettings()["grace_egm"].GetBoolValue())
		})
	}
}

func TestAPIUefiSettingsProfileUpdateRequest_Validate(t *testing.T) {
	cases := []struct {
		name        string
		body        string
		profileName string
		wantVersion *string
		wantError   string
	}{
		{
			name:        "without version",
			body:        `{"siteId":"` + testUefiSettingsSiteID + `","hardwareClasses":["` + testUefiSettingsHardwareClass + `"],"settings":{"numa_zones_per_socket":4}}`,
			profileName: testUefiSettingsProfileName,
		},
		{
			name:        "with version",
			body:        `{"siteId":"` + testUefiSettingsSiteID + `","hardwareClasses":["` + testUefiSettingsHardwareClass + `"],"settings":{"numa_zones_per_socket":4},"ifVersionMatch":"` + testUefiSettingsVersion + `"}`,
			profileName: testUefiSettingsProfileName,
			wantVersion: cutil.GetPtr(testUefiSettingsVersion),
		},
		{
			name:        "name in body is ignored",
			body:        `{"siteId":"` + testUefiSettingsSiteID + `","name":"other","hardwareClasses":["` + testUefiSettingsHardwareClass + `"],"settings":{"numa_zones_per_socket":4}}`,
			profileName: testUefiSettingsProfileName,
		},
		{
			name:        "malformed version",
			body:        `{"siteId":"` + testUefiSettingsSiteID + `","hardwareClasses":["` + testUefiSettingsHardwareClass + `"],"settings":{"numa_zones_per_socket":4},"ifVersionMatch":"2"}`,
			profileName: testUefiSettingsProfileName,
			wantError:   "ifVersionMatch: version must use V<counter>-T<microseconds> format",
		},
		{
			name:        "invalid path name",
			body:        `{"siteId":"` + testUefiSettingsSiteID + `","hardwareClasses":["` + testUefiSettingsHardwareClass + `"],"settings":{"numa_zones_per_socket":4}}`,
			profileName: "Numa",
			wantError:   "name: must be lowercase letters, digits and '-'",
		},
		{
			name:        "missing hardware classes",
			body:        `{"siteId":"` + testUefiSettingsSiteID + `","settings":{"numa_zones_per_socket":4}}`,
			profileName: testUefiSettingsProfileName,
			wantError:   "hardwareClasses: a value is required",
		},
		{
			name:        "missing settings",
			body:        `{"siteId":"` + testUefiSettingsSiteID + `","hardwareClasses":["` + testUefiSettingsHardwareClass + `"]}`,
			profileName: testUefiSettingsProfileName,
			wantError:   "settings: a value is required",
		},
		{
			name:        "missing site",
			body:        `{"hardwareClasses":["` + testUefiSettingsHardwareClass + `"],"settings":{"numa_zones_per_socket":4}}`,
			profileName: testUefiSettingsProfileName,
			wantError:   "siteId: a value is required",
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			var req APIUefiSettingsProfileUpdateRequest
			require.NoError(t, json.Unmarshal([]byte(tc.body), &req))
			req.Name = tc.profileName
			err := req.Validate()
			if tc.wantError != "" {
				require.ErrorContains(t, err, tc.wantError)
				return
			}
			require.NoError(t, err)
			protoReq := req.ToProto()
			assert.Equal(t, tc.profileName, protoReq.GetName())
			assert.Equal(t, []string{testUefiSettingsHardwareClass}, protoReq.GetHardwareClasses())
			assert.Equal(t, float64(4), protoReq.GetSettings()["numa_zones_per_socket"].GetNumberValue())
			assert.Equal(t, tc.wantVersion, protoReq.IfVersionMatch)
		})
	}
}

func TestAPIUefiSettingsProfileDeleteRequest_Validate(t *testing.T) {
	cases := []struct {
		name        string
		profileName string
		version     *string
		wantError   string
	}{
		{name: "without version", profileName: testUefiSettingsProfileName},
		{name: "with version", profileName: testUefiSettingsProfileName, version: cutil.GetPtr(testUefiSettingsVersion)},
		{name: "empty version", profileName: testUefiSettingsProfileName, version: cutil.GetPtr(""), wantError: "ifVersionMatch: version must use"},
		{name: "invalid name", profileName: "numa_two", wantError: "name: must be lowercase letters, digits and '-'"},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			req := APIUefiSettingsProfileDeleteRequest{Name: tc.profileName, IfVersionMatch: tc.version}
			err := req.Validate()
			if tc.wantError != "" {
				require.ErrorContains(t, err, tc.wantError)
				return
			}
			require.NoError(t, err)
			protoReq := req.ToProto()
			assert.Equal(t, tc.profileName, protoReq.GetName())
			assert.Equal(t, tc.version, protoReq.IfVersionMatch)
		})
	}
}

func TestAPIUefiSettingsProfileGetAllRequest_Validate(t *testing.T) {
	cases := []struct {
		name          string
		hardwareClass *string
		wantError     string
	}{
		{name: "no filter"},
		{name: "hardware class", hardwareClass: cutil.GetPtr(testUefiSettingsHardwareClass)},
		{name: "empty hardware class", hardwareClass: cutil.GetPtr(""), wantError: "hardwareClass: a value is required"},
		{name: "invalid hardware class", hardwareClass: cutil.GetPtr("any"), wantError: "hardwareClass: must be <manufacturer>_<model>"},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			req := APIUefiSettingsProfileGetAllRequest{HardwareClass: tc.hardwareClass}
			err := req.Validate()
			if tc.wantError != "" {
				require.ErrorContains(t, err, tc.wantError)
				return
			}
			require.NoError(t, err)
			assert.Equal(t, tc.hardwareClass, req.ToProto().HardwareClass)
		})
	}
}

func TestAPIUefiSettingsProfile_FromProto(t *testing.T) {
	updated := time.Date(2026, 11, 30, 12, 0, 0, 0, time.UTC)
	cases := []struct {
		name    string
		profile *corev1.UefiSettingsProfile
		want    APIUefiSettingsProfile
	}{
		{
			name: "profile",
			profile: &corev1.UefiSettingsProfile{
				Name:            testUefiSettingsProfileName,
				Version:         testUefiSettingsVersion,
				HardwareClasses: []string{"dell-inc_poweredge-r750", testUefiSettingsHardwareClass},
				Settings:        map[string]*structpb.Value{"numa_zones_per_socket": structpb.NewNumberValue(2)},
				UpdatedAt:       timestamppb.New(updated),
				UpdatedBy:       "spiffe-service-id/elektra-site-agent",
			},
			want: APIUefiSettingsProfile{
				Name:            testUefiSettingsProfileName,
				Version:         testUefiSettingsVersion,
				HardwareClasses: []string{"dell-inc_poweredge-r750", testUefiSettingsHardwareClass},
				Settings:        APIUefiSettings{"numa_zones_per_socket": float64(2)},
				Updated:         updated,
				UpdatedBy:       "spiffe-service-id/elektra-site-agent",
			},
		},
		{
			name:    "no hardware classes is an empty list",
			profile: &corev1.UefiSettingsProfile{Name: testUefiSettingsProfileName, UpdatedAt: timestamppb.New(updated)},
			want:    APIUefiSettingsProfile{Name: testUefiSettingsProfileName, HardwareClasses: []string{}, Updated: updated},
		},
		{
			name:    "nil keeps the receiver",
			profile: nil,
			want:    APIUefiSettingsProfile{Name: "kept"},
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			got := APIUefiSettingsProfile{Name: "kept"}
			got.FromProto(tc.profile)
			assert.Equal(t, tc.want, got)
		})
	}
}

func TestAPIUefiSettingsProfiles_FromProto(t *testing.T) {
	cases := []struct {
		name     string
		profiles []*corev1.UefiSettingsProfile
		want     []string
	}{
		{
			name: "two profiles",
			profiles: []*corev1.UefiSettingsProfile{
				{Name: "egm-on", HardwareClasses: []string{"nvidia_gb200"}, Settings: map[string]*structpb.Value{"grace_egm": structpb.NewBoolValue(true)}},
				{Name: testUefiSettingsProfileName, HardwareClasses: []string{testUefiSettingsHardwareClass}, Settings: map[string]*structpb.Value{"numa_zones_per_socket": structpb.NewNumberValue(2)}},
			},
			want: []string{"egm-on", testUefiSettingsProfileName},
		},
		{name: "none", profiles: nil, want: []string{}},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			var got APIUefiSettingsProfiles
			got.FromProto(tc.profiles)
			require.NotNil(t, got)
			names := make([]string, 0, len(got))
			for _, profile := range got {
				names = append(names, profile.Name)
			}
			assert.Equal(t, tc.want, names)
			data, err := json.Marshal(got)
			require.NoError(t, err)
			assert.True(t, strings.HasPrefix(string(data), "["))
		})
	}
}

func TestNewAPIInstanceUefiSettings(t *testing.T) {
	observed := time.Date(2026, 12, 1, 9, 30, 0, 0, time.UTC)
	status := func(phase corev1.InstanceUefiSettingsPhase, drift ...*corev1.InstanceUefiSettingDrift) *cdbm.InstanceUefiSettingsStatus {
		return &cdbm.InstanceUefiSettingsStatus{InstanceUefiSettingsStatus: &corev1.InstanceUefiSettingsStatus{
			Profile:         testUefiSettingsProfileName,
			ProfileVersion:  testUefiSettingsVersion,
			HardwareClass:   testUefiSettingsHardwareClass,
			BaselineVersion: "V3-T1789147100000000",
			Phase:           phase,
			Drift:           drift,
		}}
	}
	withObserved := status(corev1.InstanceUefiSettingsPhase_INSTANCE_UEFI_SETTINGS_PHASE_APPLIED,
		&corev1.InstanceUefiSettingDrift{Attribute: "Processors_SNC", Expected: `"SNC2"`, Actual: cutil.GetPtr(`"Disabled"`)},
		&corev1.InstanceUefiSettingDrift{Attribute: "EGM", Expected: `true`},
		&corev1.InstanceUefiSettingDrift{Attribute: "NumaZones", Expected: `2`, Actual: cutil.GetPtr(`1.5`)},
		&corev1.InstanceUefiSettingDrift{Attribute: "Raw", Expected: `not json`, Actual: cutil.GetPtr(`{"a":1}`)},
	)
	withObserved.ObservedAt = timestamppb.New(observed)
	failed := status(corev1.InstanceUefiSettingsPhase_INSTANCE_UEFI_SETTINGS_PHASE_FAILED)
	failed.Failure = cutil.GetPtr("UEFI settings profile numa-two-zones V2 did not take effect after 4 passes")

	cases := []struct {
		name   string
		status *cdbm.InstanceUefiSettingsStatus
		want   *APIInstanceUefiSettings
	}{
		{name: "no status", status: nil, want: nil},
		{name: "empty wrapper", status: &cdbm.InstanceUefiSettingsStatus{}, want: nil},
		{
			name:   "pending",
			status: status(corev1.InstanceUefiSettingsPhase_INSTANCE_UEFI_SETTINGS_PHASE_PENDING),
			want: &APIInstanceUefiSettings{
				Profile: testUefiSettingsProfileName, ProfileVersion: testUefiSettingsVersion, HardwareClass: testUefiSettingsHardwareClass,
				BaselineVersion: "V3-T1789147100000000", Phase: InstanceUefiSettingsPhasePending, Drift: []APIInstanceUefiSettingDrift{},
			},
		},
		{
			name:   "applying",
			status: status(corev1.InstanceUefiSettingsPhase_INSTANCE_UEFI_SETTINGS_PHASE_APPLYING),
			want: &APIInstanceUefiSettings{
				Profile: testUefiSettingsProfileName, ProfileVersion: testUefiSettingsVersion, HardwareClass: testUefiSettingsHardwareClass,
				BaselineVersion: "V3-T1789147100000000", Phase: InstanceUefiSettingsPhaseApplying, Drift: []APIInstanceUefiSettingDrift{},
			},
		},
		{
			name:   "applied with drift",
			status: withObserved,
			want: &APIInstanceUefiSettings{
				Profile: testUefiSettingsProfileName, ProfileVersion: testUefiSettingsVersion, HardwareClass: testUefiSettingsHardwareClass,
				BaselineVersion: "V3-T1789147100000000", Phase: InstanceUefiSettingsPhaseApplied,
				Drift: []APIInstanceUefiSettingDrift{
					{Setting: "Processors_SNC", Expected: "SNC2", Actual: "Disabled"},
					{Setting: "EGM", Expected: true, Actual: nil},
					{Setting: "NumaZones", Expected: float64(2), Actual: "1.5"},
					{Setting: "Raw", Expected: "not json", Actual: `{"a":1}`},
				},
				Observed: &observed,
			},
		},
		{
			name:   "failed",
			status: failed,
			want: &APIInstanceUefiSettings{
				Profile: testUefiSettingsProfileName, ProfileVersion: testUefiSettingsVersion, HardwareClass: testUefiSettingsHardwareClass,
				BaselineVersion: "V3-T1789147100000000", Phase: InstanceUefiSettingsPhaseFailed, Drift: []APIInstanceUefiSettingDrift{},
				Failure: cutil.GetPtr("UEFI settings profile numa-two-zones V2 did not take effect after 4 passes"),
			},
		},
		{
			name:   "unknown phase",
			status: status(corev1.InstanceUefiSettingsPhase(9)),
			want: &APIInstanceUefiSettings{
				Profile: testUefiSettingsProfileName, ProfileVersion: testUefiSettingsVersion, HardwareClass: testUefiSettingsHardwareClass,
				BaselineVersion: "V3-T1789147100000000", Phase: InstanceUefiSettingsPhaseUnknown, Drift: []APIInstanceUefiSettingDrift{},
			},
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			got := NewAPIInstanceUefiSettings(tc.status)
			assert.Equal(t, tc.want, got)
			if got == nil {
				return
			}
			data, err := json.Marshal(got)
			require.NoError(t, err)
			assert.Contains(t, string(data), `"drift":[`)
		})
	}
}
