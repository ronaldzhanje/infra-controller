// SPDX-FileCopyrightText: Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

package model

import (
	"encoding/json"
	"fmt"
	"math"
	"regexp"
	"time"

	validation "github.com/go-ozzo/ozzo-validation/v4"
	validationis "github.com/go-ozzo/ozzo-validation/v4/is"

	cdbm "github.com/NVIDIA/infra-controller/rest-api/db/pkg/db/model"
	corev1 "github.com/NVIDIA/infra-controller/rest-api/proto/core/gen/v1"
)

const (
	maxUefiSettingsProfileNameBytes       = 63
	maxUefiSettingsProfileHardwareClasses = 64
)

var uefiSettingsProfileNameRegexp = regexp.MustCompile(`^[a-z0-9]([a-z0-9-]*[a-z0-9])?$`)

func uefiSettingsProfileNameRules() []validation.Rule {
	return []validation.Rule{
		validation.Required.Error(validationErrorValueRequired),
		validation.Length(1, maxUefiSettingsProfileNameBytes),
		validation.Match(uefiSettingsProfileNameRegexp).
			Error("must be lowercase letters, digits and '-', starting and ending with a letter or digit"),
	}
}

// ValidateUefiSettingsProfileName checks a UEFI settings profile name named in a request path.
func ValidateUefiSettingsProfileName(name string) error {
	return validation.Errors{
		"name": validation.Validate(name, uefiSettingsProfileNameRules()...),
	}.Filter()
}

// APIUefiSettingsHardwareClasses lists the hardware classes a UEFI settings profile supports.
type APIUefiSettingsHardwareClasses []string

// Validate checks each hardware class and that none is listed twice.
func (h APIUefiSettingsHardwareClasses) Validate() error {
	err := validation.Validate([]string(h),
		validation.Required.Error(validationErrorValueRequired),
		validation.Length(1, maxUefiSettingsProfileHardwareClasses),
		validation.Each(uefiSettingsHardwareClassRules()...),
	)
	if err != nil {
		return err
	}
	seen := make(map[string]struct{}, len(h))
	for _, hardwareClass := range h {
		_, listed := seen[hardwareClass]
		if listed {
			return fmt.Errorf("hardware class %q is listed more than once", hardwareClass)
		}
		seen[hardwareClass] = struct{}{}
	}
	return nil
}

// APIUefiSettingsProfileCreateRequest creates a UEFI settings profile.
type APIUefiSettingsProfileCreateRequest struct {
	SiteID          string                         `json:"siteId"`
	Name            string                         `json:"name"`
	HardwareClasses APIUefiSettingsHardwareClasses `json:"hardwareClasses"`
	Settings        APIUefiSettings                `json:"settings"`
}

// Validate checks a profile creation request.
func (r *APIUefiSettingsProfileCreateRequest) Validate() error {
	return validation.ValidateStruct(r,
		validation.Field(&r.SiteID, validation.Required.Error(validationErrorValueRequired), validationis.UUID.Error(validationErrorInvalidUUID)),
		validation.Field(&r.Name, uefiSettingsProfileNameRules()...),
		validation.Field(&r.HardwareClasses),
		validation.Field(&r.Settings, uefiSettingsRules()...),
	)
}

// ToProto converts a validated profile creation request to its Core message.
func (r *APIUefiSettingsProfileCreateRequest) ToProto() *corev1.CreateUefiSettingsProfileRequest {
	return &corev1.CreateUefiSettingsProfileRequest{
		Name:            r.Name,
		HardwareClasses: r.HardwareClasses,
		Settings:        r.Settings.ToProto(),
	}
}

// APIUefiSettingsProfileUpdateRequest replaces the hardware classes and settings of a UEFI settings profile.
type APIUefiSettingsProfileUpdateRequest struct {
	SiteID          string                         `json:"siteId"`
	HardwareClasses APIUefiSettingsHardwareClasses `json:"hardwareClasses"`
	Settings        APIUefiSettings                `json:"settings"`
	IfVersionMatch  *string                        `json:"ifVersionMatch"`
	Name            string                         `json:"-"`
}

// Validate checks a profile update request, starting with the name from the path.
func (r *APIUefiSettingsProfileUpdateRequest) Validate() error {
	err := ValidateUefiSettingsProfileName(r.Name)
	if err != nil {
		return err
	}
	return validation.ValidateStruct(r,
		validation.Field(&r.SiteID, validation.Required.Error(validationErrorValueRequired), validationis.UUID.Error(validationErrorInvalidUUID)),
		validation.Field(&r.HardwareClasses),
		validation.Field(&r.Settings, uefiSettingsRules()...),
		validation.Field(&r.IfVersionMatch, validation.By(validateCoreConfigVersionMatch)),
	)
}

// ToProto converts a validated profile update request to its Core message.
func (r *APIUefiSettingsProfileUpdateRequest) ToProto() *corev1.UpdateUefiSettingsProfileRequest {
	return &corev1.UpdateUefiSettingsProfileRequest{
		Name:            r.Name,
		HardwareClasses: r.HardwareClasses,
		Settings:        r.Settings.ToProto(),
		IfVersionMatch:  r.IfVersionMatch,
	}
}

// APIUefiSettingsProfileDeleteRequest deletes a UEFI settings profile.
type APIUefiSettingsProfileDeleteRequest struct {
	Name           string  `json:"-"`
	IfVersionMatch *string `json:"-"`
}

// Validate checks the name and optional version of a deletion.
func (r *APIUefiSettingsProfileDeleteRequest) Validate() error {
	return validation.Errors{
		"name":           validation.Validate(r.Name, uefiSettingsProfileNameRules()...),
		"ifVersionMatch": validation.Validate(r.IfVersionMatch, validation.By(validateCoreConfigVersionMatch)),
	}.Filter()
}

// ToProto converts a validated profile deletion request to its Core message.
func (r *APIUefiSettingsProfileDeleteRequest) ToProto() *corev1.DeleteUefiSettingsProfileRequest {
	return &corev1.DeleteUefiSettingsProfileRequest{
		Name:           r.Name,
		IfVersionMatch: r.IfVersionMatch,
	}
}

// APIUefiSettingsProfileGetAllRequest filters the UEFI settings profiles of a Site.
type APIUefiSettingsProfileGetAllRequest struct {
	HardwareClass *string `json:"-"`
}

// Validate checks the optional hardware class filter.
func (r *APIUefiSettingsProfileGetAllRequest) Validate() error {
	return validation.Errors{
		"hardwareClass": validation.Validate(r.HardwareClass,
			validation.When(r.HardwareClass != nil, uefiSettingsHardwareClassRules()...)),
	}.Filter()
}

// ToProto converts a validated profile list request to its Core message.
func (r *APIUefiSettingsProfileGetAllRequest) ToProto() *corev1.ListUefiSettingsProfilesRequest {
	return &corev1.ListUefiSettingsProfilesRequest{HardwareClass: r.HardwareClass}
}

// APIUefiSettingsProfile is a UEFI settings profile: settings by common name for the hardware classes it supports.
type APIUefiSettingsProfile struct {
	Name            string          `json:"name"`
	Version         string          `json:"version"`
	HardwareClasses []string        `json:"hardwareClasses"`
	Settings        APIUefiSettings `json:"settings"`
	Updated         time.Time       `json:"updated"`
	UpdatedBy       string          `json:"updatedBy"`
}

// FromProto converts a Core UEFI settings profile.
func (r *APIUefiSettingsProfile) FromProto(profile *corev1.UefiSettingsProfile) {
	if profile == nil {
		return
	}
	*r = APIUefiSettingsProfile{
		Name:            profile.GetName(),
		Version:         profile.GetVersion(),
		HardwareClasses: append([]string{}, profile.GetHardwareClasses()...),
		Updated:         profile.GetUpdatedAt().AsTime().UTC(),
		UpdatedBy:       profile.GetUpdatedBy(),
	}
	r.Settings.FromProto(profile.GetSettings())
}

// APIUefiSettingsProfiles is a list of UEFI settings profiles.
type APIUefiSettingsProfiles []APIUefiSettingsProfile

// FromProto converts Core UEFI settings profiles.
func (r *APIUefiSettingsProfiles) FromProto(profiles []*corev1.UefiSettingsProfile) {
	result := make(APIUefiSettingsProfiles, len(profiles))
	for i, profile := range profiles {
		result[i].FromProto(profile)
	}
	*r = result
}

// Phases of writing an Instance's UEFI settings profile before handover.
const (
	InstanceUefiSettingsPhasePending  = "Pending"
	InstanceUefiSettingsPhaseApplying = "Applying"
	InstanceUefiSettingsPhaseApplied  = "Applied"
	InstanceUefiSettingsPhaseFailed   = "Failed"
	InstanceUefiSettingsPhaseUnknown  = "Unknown"
)

var instanceUefiSettingsPhaseFromProto = map[corev1.InstanceUefiSettingsPhase]string{
	corev1.InstanceUefiSettingsPhase_INSTANCE_UEFI_SETTINGS_PHASE_PENDING:  InstanceUefiSettingsPhasePending,
	corev1.InstanceUefiSettingsPhase_INSTANCE_UEFI_SETTINGS_PHASE_APPLYING: InstanceUefiSettingsPhaseApplying,
	corev1.InstanceUefiSettingsPhase_INSTANCE_UEFI_SETTINGS_PHASE_APPLIED:  InstanceUefiSettingsPhaseApplied,
	corev1.InstanceUefiSettingsPhase_INSTANCE_UEFI_SETTINGS_PHASE_FAILED:   InstanceUefiSettingsPhaseFailed,
}

// APIInstanceUefiSettingDrift is one UEFI setting whose value on the Machine differs from the Instance's.
type APIInstanceUefiSettingDrift struct {
	Setting  string `json:"setting"`
	Expected any    `json:"expected"`
	Actual   any    `json:"actual"`
}

// APIInstanceUefiSettings is the UEFI settings an Instance holds from creation until its release completes.
type APIInstanceUefiSettings struct {
	Profile         string                        `json:"profile"`
	ProfileVersion  string                        `json:"profileVersion"`
	HardwareClass   string                        `json:"hardwareClass"`
	BaselineVersion string                        `json:"baselineVersion"`
	Phase           string                        `json:"phase"`
	Drift           []APIInstanceUefiSettingDrift `json:"drift"`
	Observed        *time.Time                    `json:"observed"`
	Failure         *string                       `json:"failure"`
}

// NewAPIInstanceUefiSettings returns the UEFI settings status Core last reported for an Instance, or nil when it holds none.
func NewAPIInstanceUefiSettings(status *cdbm.InstanceUefiSettingsStatus) *APIInstanceUefiSettings {
	if status == nil || status.InstanceUefiSettingsStatus == nil {
		return nil
	}
	phase, known := instanceUefiSettingsPhaseFromProto[status.GetPhase()]
	if !known {
		phase = InstanceUefiSettingsPhaseUnknown
	}
	result := &APIInstanceUefiSettings{
		Profile:         status.GetProfile(),
		ProfileVersion:  status.GetProfileVersion(),
		HardwareClass:   status.GetHardwareClass(),
		BaselineVersion: status.GetBaselineVersion(),
		Phase:           phase,
		Drift:           make([]APIInstanceUefiSettingDrift, 0, len(status.GetDrift())),
		Failure:         status.Failure,
	}
	if status.GetObservedAt() != nil {
		observed := status.GetObservedAt().AsTime().UTC()
		result.Observed = &observed
	}
	for _, drift := range status.GetDrift() {
		entry := APIInstanceUefiSettingDrift{
			Setting:  drift.GetAttribute(),
			Expected: uefiSettingValueFromJSON(drift.GetExpected()),
		}
		if drift.Actual != nil {
			entry.Actual = uefiSettingValueFromJSON(drift.GetActual())
		}
		result.Drift = append(result.Drift, entry)
	}
	return result
}

func uefiSettingValueFromJSON(text string) any {
	var value any
	err := json.Unmarshal([]byte(text), &value)
	if err != nil {
		return text
	}
	switch typed := value.(type) {
	case string, bool:
		return value
	case float64:
		if typed == math.Trunc(typed) {
			return value
		}
	}
	return text
}
