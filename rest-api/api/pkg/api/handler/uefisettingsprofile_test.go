// SPDX-FileCopyrightText: Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

package handler

import (
	"bytes"
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"github.com/google/uuid"
	"github.com/labstack/echo/v4"
	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
	"google.golang.org/grpc/codes"
	"google.golang.org/protobuf/encoding/protojson"
	"google.golang.org/protobuf/types/known/structpb"
	"google.golang.org/protobuf/types/known/timestamppb"

	"github.com/NVIDIA/infra-controller/rest-api/api/pkg/api/handler/util/common"
	"github.com/NVIDIA/infra-controller/rest-api/api/pkg/api/model"
	authz "github.com/NVIDIA/infra-controller/rest-api/auth/pkg/authorization"
	cutil "github.com/NVIDIA/infra-controller/rest-api/common/pkg/util"
	cdbm "github.com/NVIDIA/infra-controller/rest-api/db/pkg/db/model"
	corev1 "github.com/NVIDIA/infra-controller/rest-api/proto/core/gen/v1"
)

const (
	testUefiSettingsProfileName    = "numa-two-zones"
	testUefiSettingsProfileVersion = "V2-T1789147200000000"
	testUefiSettingsProfileLibre   = "UEFI settings profiles are not supported on this site: it uses the libredfish " +
		"BMC backend; set bmc_backend = \"drivers\""
	testUefiSettingsProfileUnknown = "UEFI setting 'numa_mode' is not a common setting; a profile names one of " +
		"numa_zones_per_socket, grace_egm"
	testUefiSettingsProfileUnmapped = "BIOS driver lenovo-xcc-bios of hardware class 'lenovo_thinksystem-sr675-v3' maps " +
		"numa_zones_per_socket to Processors_SNC for 1, 2, 4 only, not 8; use one of those values, or add 8 to that driver's mapping"
	testUefiSettingsProfileNoBaseline = "hardware class 'lenovo_thinksystem-sr675-v3' has no UEFI settings baseline, so " +
		"release could not put back Processors_SNC; create a baseline for 'lenovo_thinksystem-sr675-v3' that sets Processors_SNC first"
	testUefiSettingsProfileNotFound = "UEFI settings profile not found: " + testUefiSettingsProfileName
)

type uefiSettingsProfileAccess int

const (
	uefiSettingsProfileProviderAccess uefiSettingsProfileAccess = iota
	uefiSettingsProfileTenantWithSite
	uefiSettingsProfileTenantWithoutSite
	uefiSettingsProfileOtherProviderSite
	uefiSettingsProfileTenantAtOtherProviderSite
)

func TestCreateUefiSettingsProfileHandler_Handle(t *testing.T) {
	validBody := func(siteID string) any {
		return map[string]any{
			"siteId":          siteID,
			"name":            testUefiSettingsProfileName,
			"hardwareClasses": []string{testUefiSettingsBaselineClass},
			"settings":        map[string]any{"numa_zones_per_socket": 2},
		}
	}
	cases := []struct {
		name        string
		roles       []string
		body        func(siteID string) any
		coreErr     error
		wantStatus  int
		wantMessage string
		wantProxied bool
	}{
		{name: "created", body: validBody, wantStatus: http.StatusCreated, wantProxied: true},
		{
			name:        "malformed body",
			body:        func(string) any { return "invalid" },
			wantStatus:  http.StatusBadRequest,
			wantMessage: "Failed to parse request data, potentially invalid structure",
		},
		{
			name: "invalid name",
			body: func(siteID string) any {
				return map[string]any{"siteId": siteID, "name": "Two Zones", "hardwareClasses": []string{testUefiSettingsBaselineClass}, "settings": map[string]any{"grace_egm": true}}
			},
			wantStatus:  http.StatusBadRequest,
			wantMessage: "Error validating UEFI Settings Profile creation request data",
		},
		{
			name: "repeated hardware class",
			body: func(siteID string) any {
				return map[string]any{"siteId": siteID, "name": testUefiSettingsProfileName, "hardwareClasses": []string{testUefiSettingsBaselineClass, testUefiSettingsBaselineClass}, "settings": map[string]any{"grace_egm": true}}
			},
			wantStatus:  http.StatusBadRequest,
			wantMessage: "Error validating UEFI Settings Profile creation request data",
		},
		{
			name:        "tenant admin",
			roles:       []string{authz.TenantAdminRole},
			body:        validBody,
			wantStatus:  http.StatusForbidden,
			wantMessage: "User does not have Provider Admin role with org",
		},
		{
			name:        "profile exists",
			body:        validBody,
			coreErr:     uefiSettingsBaselineCoreError(codes.AlreadyExists, "UEFI settings profile already exists: "+testUefiSettingsProfileName),
			wantStatus:  http.StatusConflict,
			wantMessage: "UEFI settings profile already exists: " + testUefiSettingsProfileName,
			wantProxied: true,
		},
		{
			name:        "not a common setting",
			body:        validBody,
			coreErr:     uefiSettingsBaselineCoreError(codes.InvalidArgument, testUefiSettingsProfileUnknown),
			wantStatus:  http.StatusBadRequest,
			wantMessage: testUefiSettingsProfileUnknown,
			wantProxied: true,
		},
		{
			name:        "value the driver does not map",
			body:        validBody,
			coreErr:     uefiSettingsBaselineCoreError(codes.InvalidArgument, testUefiSettingsProfileUnmapped),
			wantStatus:  http.StatusBadRequest,
			wantMessage: testUefiSettingsProfileUnmapped,
			wantProxied: true,
		},
		{
			name:        "no baseline",
			body:        validBody,
			coreErr:     uefiSettingsBaselineCoreError(codes.FailedPrecondition, testUefiSettingsProfileNoBaseline),
			wantStatus:  http.StatusPreconditionFailed,
			wantMessage: testUefiSettingsProfileNoBaseline,
			wantProxied: true,
		},
		{
			name:        "unresolved drivers",
			body:        validBody,
			coreErr:     uefiSettingsBaselineCoreError(codes.FailedPrecondition, testUefiSettingsUnresolvedDrivers),
			wantStatus:  http.StatusPreconditionFailed,
			wantMessage: testUefiSettingsUnresolvedDrivers,
			wantProxied: true,
		},
		{
			name:        "libredfish site",
			body:        validBody,
			coreErr:     uefiSettingsBaselineCoreError(codes.Unimplemented, testUefiSettingsProfileLibre),
			wantStatus:  http.StatusNotImplemented,
			wantMessage: testUefiSettingsProfileLibre,
			wantProxied: true,
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			fixture := newUefiSettingsBaselineHandlerFixture(t, tc.roles, testUefiSettingsProfileProto(), tc.coreErr)
			handler := NewCreateUefiSettingsProfileHandler(fixture.dbSession, fixture.scp)

			rec := uefiSettingsProfileRequest(t, fixture, handler.Handle, http.MethodPost, "/", "", tc.body(fixture.siteID))

			assert.Equal(t, tc.wantStatus, rec.Code)
			if !tc.wantProxied {
				assert.Empty(t, fixture.proxiedReq.FullMethod)
				assertUefiSettingsBaselineErrorMessage(t, rec, tc.wantMessage)
				return
			}
			assert.Equal(t, corev1.Forge_CreateUefiSettingsProfile_FullMethodName, fixture.proxiedReq.FullMethod)
			var coreReq corev1.CreateUefiSettingsProfileRequest
			require.NoError(t, protojson.Unmarshal(fixture.proxiedReq.RequestJSON, &coreReq))
			assert.Equal(t, testUefiSettingsProfileName, coreReq.GetName())
			assert.Equal(t, []string{testUefiSettingsBaselineClass}, coreReq.GetHardwareClasses())
			assert.Equal(t, float64(2), coreReq.GetSettings()["numa_zones_per_socket"].GetNumberValue())
			if tc.coreErr != nil {
				assert.Contains(t, uefiSettingsBaselineErrorMessage(t, rec), tc.wantMessage)
				assert.NotContains(t, rec.Body.String(), "activity failed")
				return
			}
			assertUefiSettingsProfileResponse(t, rec)
		})
	}
}

func TestGetAllUefiSettingsProfileHandler_Handle(t *testing.T) {
	profiles := &corev1.ListUefiSettingsProfilesResponse{Profiles: []*corev1.UefiSettingsProfile{
		{Name: "egm-on", Version: "V1-T1789147200000000", HardwareClasses: []string{"nvidia_gb200"}, Settings: map[string]*structpb.Value{"grace_egm": structpb.NewBoolValue(true)}},
		testUefiSettingsProfileProto(),
	}}
	cases := []struct {
		name          string
		roles         []string
		access        uefiSettingsProfileAccess
		query         string
		omitSite      bool
		response      *corev1.ListUefiSettingsProfilesResponse
		wantStatus    int
		wantMessage   string
		wantNames     []string
		wantClass     *string
		wantProxied   bool
		wantFullClass bool
	}{
		{
			name:        "provider admin",
			response:    profiles,
			wantStatus:  http.StatusOK,
			wantNames:   []string{"egm-on", testUefiSettingsProfileName},
			wantProxied: true,
		},
		{
			name:        "hardware class filter",
			query:       "&hardwareClass=" + testUefiSettingsBaselineClass,
			response:    &corev1.ListUefiSettingsProfilesResponse{Profiles: []*corev1.UefiSettingsProfile{testUefiSettingsProfileProto()}},
			wantStatus:  http.StatusOK,
			wantNames:   []string{testUefiSettingsProfileName},
			wantClass:   cutil.GetPtr(testUefiSettingsBaselineClass),
			wantProxied: true,
		},
		{
			name:        "no profiles",
			response:    &corev1.ListUefiSettingsProfilesResponse{},
			wantStatus:  http.StatusOK,
			wantNames:   []string{},
			wantProxied: true,
		},
		{
			name:        "tenant admin with an allocation at the site",
			roles:       []string{authz.TenantAdminRole},
			access:      uefiSettingsProfileTenantWithSite,
			response:    profiles,
			wantStatus:  http.StatusOK,
			wantNames:   []string{"egm-on", testUefiSettingsProfileName},
			wantProxied: true,
		},
		{
			name:        "tenant admin without access to the site",
			roles:       []string{authz.TenantAdminRole},
			access:      uefiSettingsProfileTenantWithoutSite,
			wantStatus:  http.StatusForbidden,
			wantMessage: "Tenant does not have access to Site specified in request",
		},
		{
			name:        "provider admin of another provider's site",
			access:      uefiSettingsProfileOtherProviderSite,
			wantStatus:  http.StatusForbidden,
			wantMessage: "Site specified in request doesn't belong to current org's Provider",
		},
		{
			name:        "invalid hardware class",
			query:       "&hardwareClass=any",
			wantStatus:  http.StatusBadRequest,
			wantMessage: "Error validating UEFI Settings Profile retrieval request data",
		},
		{
			name:        "missing site",
			omitSite:    true,
			wantStatus:  http.StatusBadRequest,
			wantMessage: "Could not find Site with ID specified in request data: ",
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			fixture := newUefiSettingsBaselineHandlerFixture(t, tc.roles, tc.response, nil)
			siteID := grantUefiSettingsProfileAccess(t, fixture, tc.access)
			handler := NewGetAllUefiSettingsProfileHandler(fixture.dbSession, fixture.scp)
			target := "/?siteId=" + siteID + tc.query
			if tc.omitSite {
				target = "/?" + tc.query
			}

			rec := uefiSettingsProfileRequest(t, fixture, handler.Handle, http.MethodGet, target, "", nil)

			assert.Equal(t, tc.wantStatus, rec.Code)
			if !tc.wantProxied {
				assert.Empty(t, fixture.proxiedReq.FullMethod)
				assertUefiSettingsBaselineErrorMessage(t, rec, tc.wantMessage)
				return
			}
			assert.Equal(t, corev1.Forge_ListUefiSettingsProfiles_FullMethodName, fixture.proxiedReq.FullMethod)
			var coreReq corev1.ListUefiSettingsProfilesRequest
			require.NoError(t, protojson.Unmarshal(fixture.proxiedReq.RequestJSON, &coreReq))
			assert.Equal(t, tc.wantClass, coreReq.HardwareClass)
			var resp []model.APIUefiSettingsProfile
			require.NoError(t, json.Unmarshal(rec.Body.Bytes(), &resp))
			require.NotNil(t, resp)
			names := make([]string, 0, len(resp))
			for _, profile := range resp {
				names = append(names, profile.Name)
			}
			assert.Equal(t, tc.wantNames, names)
		})
	}
}

func TestGetUefiSettingsProfileHandler_Handle(t *testing.T) {
	cases := []struct {
		name        string
		roles       []string
		access      uefiSettingsProfileAccess
		profileName string
		coreErr     error
		wantStatus  int
		wantMessage string
		wantProxied bool
	}{
		{
			name:        "provider admin",
			profileName: testUefiSettingsProfileName,
			wantStatus:  http.StatusOK,
			wantProxied: true,
		},
		{
			name:        "tenant admin with an allocation at the site",
			roles:       []string{authz.TenantAdminRole},
			access:      uefiSettingsProfileTenantWithSite,
			profileName: testUefiSettingsProfileName,
			wantStatus:  http.StatusOK,
			wantProxied: true,
		},
		{
			name:        "provider and tenant admin at another provider's site where the tenant has an allocation",
			roles:       []string{authz.ProviderAdminRole, authz.TenantAdminRole},
			access:      uefiSettingsProfileTenantAtOtherProviderSite,
			profileName: testUefiSettingsProfileName,
			wantStatus:  http.StatusOK,
			wantProxied: true,
		},
		{
			name:        "provider admin of another provider's site",
			access:      uefiSettingsProfileOtherProviderSite,
			profileName: testUefiSettingsProfileName,
			wantStatus:  http.StatusForbidden,
			wantMessage: "Site specified in request doesn't belong to current org's Provider",
		},
		{
			name:        "tenant admin without access to the site",
			roles:       []string{authz.TenantAdminRole},
			access:      uefiSettingsProfileTenantWithoutSite,
			profileName: testUefiSettingsProfileName,
			wantStatus:  http.StatusForbidden,
			wantMessage: "Tenant does not have access to Site specified in request",
		},
		{
			name:        "invalid name",
			profileName: "Two_Zones",
			wantStatus:  http.StatusBadRequest,
			wantMessage: "Error validating UEFI Settings Profile retrieval request data",
		},
		{
			name:        "not found",
			profileName: testUefiSettingsProfileName,
			coreErr:     uefiSettingsBaselineCoreError(codes.NotFound, testUefiSettingsProfileNotFound),
			wantStatus:  http.StatusNotFound,
			wantMessage: testUefiSettingsProfileNotFound,
			wantProxied: true,
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			fixture := newUefiSettingsBaselineHandlerFixture(t, tc.roles, testUefiSettingsProfileProto(), tc.coreErr)
			siteID := grantUefiSettingsProfileAccess(t, fixture, tc.access)
			handler := NewGetUefiSettingsProfileHandler(fixture.dbSession, fixture.scp)

			rec := uefiSettingsProfileRequest(t, fixture, handler.Handle, http.MethodGet, "/?siteId="+siteID, tc.profileName, nil)

			assert.Equal(t, tc.wantStatus, rec.Code)
			if !tc.wantProxied {
				assert.Empty(t, fixture.proxiedReq.FullMethod)
				assertUefiSettingsBaselineErrorMessage(t, rec, tc.wantMessage)
				return
			}
			assert.Equal(t, corev1.Forge_GetUefiSettingsProfile_FullMethodName, fixture.proxiedReq.FullMethod)
			var coreReq corev1.GetUefiSettingsProfileRequest
			require.NoError(t, protojson.Unmarshal(fixture.proxiedReq.RequestJSON, &coreReq))
			assert.Equal(t, tc.profileName, coreReq.GetName())
			if tc.coreErr != nil {
				assert.Contains(t, uefiSettingsBaselineErrorMessage(t, rec), tc.wantMessage)
				return
			}
			assertUefiSettingsProfileResponse(t, rec)
		})
	}
}

func TestUpdateUefiSettingsProfileHandler_Handle(t *testing.T) {
	body := func(version *string) func(siteID string) any {
		return func(siteID string) any {
			request := map[string]any{
				"siteId":          siteID,
				"hardwareClasses": []string{testUefiSettingsBaselineClass},
				"settings":        map[string]any{"numa_zones_per_socket": 4},
			}
			if version != nil {
				request["ifVersionMatch"] = *version
			}
			return request
		}
	}
	cases := []struct {
		name        string
		roles       []string
		body        func(siteID string) any
		coreErr     error
		wantStatus  int
		wantMessage string
		wantVersion *string
		wantProxied bool
	}{
		{
			name:        "with version",
			body:        body(cutil.GetPtr(testUefiSettingsProfileVersion)),
			wantStatus:  http.StatusOK,
			wantVersion: cutil.GetPtr(testUefiSettingsProfileVersion),
			wantProxied: true,
		},
		{
			name:        "without version",
			body:        body(nil),
			wantStatus:  http.StatusOK,
			wantProxied: true,
		},
		{
			name:        "malformed version",
			body:        body(cutil.GetPtr("2")),
			wantStatus:  http.StatusBadRequest,
			wantMessage: "Error validating UEFI Settings Profile update request data",
		},
		{
			name:        "tenant admin",
			roles:       []string{authz.TenantAdminRole},
			body:        body(nil),
			wantStatus:  http.StatusForbidden,
			wantMessage: "User does not have Provider Admin role with org",
		},
		{
			name:        "stale version",
			body:        body(cutil.GetPtr("V1-T1789147100000000")),
			coreErr:     uefiSettingsBaselineCoreError(codes.FailedPrecondition, "UEFI settings profile was modified concurrently"),
			wantStatus:  http.StatusPreconditionFailed,
			wantMessage: "UEFI settings profile was modified concurrently",
			wantVersion: cutil.GetPtr("V1-T1789147100000000"),
			wantProxied: true,
		},
		{
			name:        "not found",
			body:        body(nil),
			coreErr:     uefiSettingsBaselineCoreError(codes.NotFound, testUefiSettingsProfileNotFound),
			wantStatus:  http.StatusNotFound,
			wantMessage: testUefiSettingsProfileNotFound,
			wantProxied: true,
		},
		{
			name:        "value the driver does not map",
			body:        body(nil),
			coreErr:     uefiSettingsBaselineCoreError(codes.InvalidArgument, testUefiSettingsProfileUnmapped),
			wantStatus:  http.StatusBadRequest,
			wantMessage: testUefiSettingsProfileUnmapped,
			wantProxied: true,
		},
		{
			name:        "libredfish site",
			body:        body(nil),
			coreErr:     uefiSettingsBaselineCoreError(codes.Unimplemented, testUefiSettingsProfileLibre),
			wantStatus:  http.StatusNotImplemented,
			wantMessage: testUefiSettingsProfileLibre,
			wantProxied: true,
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			fixture := newUefiSettingsBaselineHandlerFixture(t, tc.roles, testUefiSettingsProfileProto(), tc.coreErr)
			handler := NewUpdateUefiSettingsProfileHandler(fixture.dbSession, fixture.scp)

			rec := uefiSettingsProfileRequest(t, fixture, handler.Handle, http.MethodPatch, "/", testUefiSettingsProfileName, tc.body(fixture.siteID))

			assert.Equal(t, tc.wantStatus, rec.Code)
			if !tc.wantProxied {
				assert.Empty(t, fixture.proxiedReq.FullMethod)
				assertUefiSettingsBaselineErrorMessage(t, rec, tc.wantMessage)
				return
			}
			assert.Equal(t, corev1.Forge_UpdateUefiSettingsProfile_FullMethodName, fixture.proxiedReq.FullMethod)
			var coreReq corev1.UpdateUefiSettingsProfileRequest
			require.NoError(t, protojson.Unmarshal(fixture.proxiedReq.RequestJSON, &coreReq))
			assert.Equal(t, testUefiSettingsProfileName, coreReq.GetName())
			assert.Equal(t, []string{testUefiSettingsBaselineClass}, coreReq.GetHardwareClasses())
			assert.Equal(t, float64(4), coreReq.GetSettings()["numa_zones_per_socket"].GetNumberValue())
			assert.Equal(t, tc.wantVersion, coreReq.IfVersionMatch)
			if tc.coreErr != nil {
				assert.Contains(t, uefiSettingsBaselineErrorMessage(t, rec), tc.wantMessage)
				return
			}
			assertUefiSettingsProfileResponse(t, rec)
		})
	}
}

func TestDeleteUefiSettingsProfileHandler_Handle(t *testing.T) {
	cases := []struct {
		name        string
		roles       []string
		profileName string
		query       string
		coreErr     error
		wantStatus  int
		wantMessage string
		wantVersion *string
		wantProxied bool
	}{
		{
			name:        "with version",
			profileName: testUefiSettingsProfileName,
			query:       "&ifVersionMatch=" + testUefiSettingsProfileVersion,
			wantStatus:  http.StatusNoContent,
			wantVersion: cutil.GetPtr(testUefiSettingsProfileVersion),
			wantProxied: true,
		},
		{
			name:        "without version",
			profileName: testUefiSettingsProfileName,
			wantStatus:  http.StatusNoContent,
			wantProxied: true,
		},
		{
			name:        "empty version",
			profileName: testUefiSettingsProfileName,
			query:       "&ifVersionMatch=",
			wantStatus:  http.StatusBadRequest,
			wantMessage: "Error validating UEFI Settings Profile deletion request data",
		},
		{
			name:        "invalid name",
			profileName: "-numa",
			wantStatus:  http.StatusBadRequest,
			wantMessage: "Error validating UEFI Settings Profile deletion request data",
		},
		{
			name:        "tenant admin",
			roles:       []string{authz.TenantAdminRole},
			profileName: testUefiSettingsProfileName,
			wantStatus:  http.StatusForbidden,
			wantMessage: "User does not have Provider Admin role with org",
		},
		{
			name:        "stale version",
			profileName: testUefiSettingsProfileName,
			query:       "&ifVersionMatch=V1-T1789147100000000",
			coreErr:     uefiSettingsBaselineCoreError(codes.FailedPrecondition, "UEFI settings profile was modified concurrently"),
			wantStatus:  http.StatusPreconditionFailed,
			wantMessage: "UEFI settings profile was modified concurrently",
			wantVersion: cutil.GetPtr("V1-T1789147100000000"),
			wantProxied: true,
		},
		{
			name:        "not found",
			profileName: testUefiSettingsProfileName,
			coreErr:     uefiSettingsBaselineCoreError(codes.NotFound, testUefiSettingsProfileNotFound),
			wantStatus:  http.StatusNotFound,
			wantMessage: testUefiSettingsProfileNotFound,
			wantProxied: true,
		},
		{
			name:        "libredfish site",
			profileName: testUefiSettingsProfileName,
			coreErr:     uefiSettingsBaselineCoreError(codes.Unimplemented, testUefiSettingsProfileLibre),
			wantStatus:  http.StatusNotImplemented,
			wantMessage: testUefiSettingsProfileLibre,
			wantProxied: true,
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			fixture := newUefiSettingsBaselineHandlerFixture(t, tc.roles, nil, tc.coreErr)
			handler := NewDeleteUefiSettingsProfileHandler(fixture.dbSession, fixture.scp)

			rec := uefiSettingsProfileRequest(t, fixture, handler.Handle, http.MethodDelete, "/?siteId="+fixture.siteID+tc.query, tc.profileName, nil)

			assert.Equal(t, tc.wantStatus, rec.Code)
			if !tc.wantProxied {
				assert.Empty(t, fixture.proxiedReq.FullMethod)
				assertUefiSettingsBaselineErrorMessage(t, rec, tc.wantMessage)
				return
			}
			assert.Equal(t, corev1.Forge_DeleteUefiSettingsProfile_FullMethodName, fixture.proxiedReq.FullMethod)
			var coreReq corev1.DeleteUefiSettingsProfileRequest
			require.NoError(t, protojson.Unmarshal(fixture.proxiedReq.RequestJSON, &coreReq))
			assert.Equal(t, tc.profileName, coreReq.GetName())
			assert.Equal(t, tc.wantVersion, coreReq.IfVersionMatch)
			if tc.coreErr != nil {
				assert.Contains(t, uefiSettingsBaselineErrorMessage(t, rec), tc.wantMessage)
				return
			}
			assert.Empty(t, rec.Body.Bytes())
		})
	}
}

func testUefiSettingsProfileProto() *corev1.UefiSettingsProfile {
	return &corev1.UefiSettingsProfile{
		Name:            testUefiSettingsProfileName,
		Version:         testUefiSettingsProfileVersion,
		HardwareClasses: []string{testUefiSettingsBaselineClass},
		Settings:        map[string]*structpb.Value{"numa_zones_per_socket": structpb.NewNumberValue(2)},
		UpdatedAt:       timestamppb.New(time.Date(2026, 11, 30, 12, 0, 0, 0, time.UTC)),
		UpdatedBy:       "spiffe-service-id/elektra-site-agent",
	}
}

func assertUefiSettingsProfileResponse(t *testing.T, rec *httptest.ResponseRecorder) {
	t.Helper()
	var resp map[string]any
	require.NoError(t, json.Unmarshal(rec.Body.Bytes(), &resp))
	assert.Equal(t, map[string]any{
		"name":            testUefiSettingsProfileName,
		"version":         testUefiSettingsProfileVersion,
		"hardwareClasses": []any{testUefiSettingsBaselineClass},
		"settings":        map[string]any{"numa_zones_per_socket": float64(2)},
		"updated":         "2026-11-30T12:00:00Z",
		"updatedBy":       "spiffe-service-id/elektra-site-agent",
	}, resp)
}

func grantUefiSettingsProfileAccess(t *testing.T, fixture uefiSettingsBaselineHandlerFixture, access uefiSettingsProfileAccess) string {
	t.Helper()
	ctx := context.Background()
	siteID, err := uuid.Parse(fixture.siteID)
	require.NoError(t, err)
	site, err := cdbm.NewSiteDAO(fixture.dbSession).GetByID(ctx, nil, siteID, nil, false, false)
	require.NoError(t, err)

	switch access {
	case uefiSettingsProfileTenantWithSite, uefiSettingsProfileTenantWithoutSite:
		tenant := common.TestBuildTenant(t, fixture.dbSession, "Test Tenant", fixture.org, fixture.user)
		if access == uefiSettingsProfileTenantWithSite {
			common.TestBuildAllocation(t, fixture.dbSession, site, tenant, "Test Allocation", fixture.user)
		}
	case uefiSettingsProfileOtherProviderSite, uefiSettingsProfileTenantAtOtherProviderSite:
		otherUser := common.TestBuildUser(t, fixture.dbSession, "other-starfleet-id", "other-org", []string{authz.ProviderAdminRole})
		otherProvider := common.TestBuildInfrastructureProvider(t, fixture.dbSession, "Other Infrastructure Provider", "other-org", otherUser)
		otherSite := common.TestBuildSite(t, fixture.dbSession, otherProvider, "Other Site", otherUser)
		otherSite, err = cdbm.NewSiteDAO(fixture.dbSession).Update(ctx, nil, cdbm.SiteUpdateInput{SiteID: otherSite.ID, Status: cutil.GetPtr(cdbm.SiteStatusRegistered)})
		require.NoError(t, err)
		fixture.scp.IDClientMap[otherSite.ID.String()] = fixture.scp.IDClientMap[fixture.siteID]
		if access == uefiSettingsProfileTenantAtOtherProviderSite {
			tenant := common.TestBuildTenant(t, fixture.dbSession, "Test Tenant", fixture.org, fixture.user)
			common.TestBuildAllocation(t, fixture.dbSession, otherSite, tenant, "Test Allocation", fixture.user)
		}
		return otherSite.ID.String()
	}
	return site.ID.String()
}

func uefiSettingsProfileRequest(t *testing.T, f uefiSettingsBaselineHandlerFixture, handler func(echo.Context) error, method, target, name string, body any) *httptest.ResponseRecorder {
	t.Helper()

	var requestBody []byte
	if body != nil {
		data, err := json.Marshal(body)
		require.NoError(t, err)
		requestBody = data
	}
	req := httptest.NewRequest(method, target, bytes.NewReader(requestBody))
	req.Header.Set(echo.HeaderContentType, echo.MIMEApplicationJSON)
	rec := httptest.NewRecorder()
	e := echo.New()
	ec := e.NewContext(req, rec)
	ec.SetParamNames("orgName", "name")
	ec.SetParamValues(f.org, name)
	ec.Set("user", f.user)

	require.NoError(t, handler(ec))
	return rec
}
