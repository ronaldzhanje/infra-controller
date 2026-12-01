// SPDX-FileCopyrightText: Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

package handler

import (
	"errors"
	"fmt"
	"net/http"

	"github.com/labstack/echo/v4"
	tclient "go.temporal.io/sdk/client"

	"github.com/NVIDIA/infra-controller/rest-api/api/pkg/api/handler/util/common"
	"github.com/NVIDIA/infra-controller/rest-api/api/pkg/api/model"
	sc "github.com/NVIDIA/infra-controller/rest-api/api/pkg/client/site"
	cutil "github.com/NVIDIA/infra-controller/rest-api/common/pkg/util"
	cdb "github.com/NVIDIA/infra-controller/rest-api/db/pkg/db"
	corev1 "github.com/NVIDIA/infra-controller/rest-api/proto/core/gen/v1"
)

func authorizeUefiSettingsProfileReader(in common.AuthorizeProviderSiteForCoreInput) (tclient.Client, string, *cutil.APIError) {
	if in.User == nil {
		in.Logger.Error().Msg("invalid User object found in request context")
		return nil, "", cutil.NewAPIError(http.StatusInternalServerError, "Failed to retrieve current user", nil)
	}

	provider, tenant, apiErr := common.IsProviderOrTenant(in.Ctx, in.Logger, in.DBSession, in.Org, in.User, false, nil)
	if apiErr != nil {
		return nil, "", apiErr
	}

	site, err := common.GetSiteFromIDString(in.Ctx, nil, in.SiteID, in.DBSession)
	if err != nil {
		if errors.Is(err, cdb.ErrDoesNotExist) || errors.Is(err, common.ErrInvalidID) {
			in.Logger.Warn().Err(err).Str("Site ID", in.SiteID).Msg("site not found in request")
			return nil, "", cutil.NewAPIError(http.StatusBadRequest,
				fmt.Sprintf("Could not find Site with ID specified in request data: %s", in.SiteID), nil)
		}
		in.Logger.Error().Err(err).Str("Site ID", in.SiteID).Msg("error retrieving Site from DB")
		return nil, "", cutil.NewAPIError(http.StatusInternalServerError, "Failed to retrieve Site due to DB error", nil)
	}

	if provider == nil || site.InfrastructureProviderID != provider.ID {
		if tenant == nil {
			return nil, "", cutil.NewAPIError(http.StatusForbidden, "Site specified in request doesn't belong to current org's Provider", nil)
		}
		err = common.ValidateTenantSiteAccess(in.Ctx, nil, in.DBSession, tenant, site.ID)
		if err != nil {
			if errors.Is(err, cdb.ErrDoesNotExist) {
				return nil, "", cutil.NewAPIError(http.StatusForbidden, "Tenant does not have access to Site specified in request", nil)
			}
			in.Logger.Error().Err(err).Msg("error checking Tenant access to Site")
			return nil, "", cutil.NewAPIError(http.StatusInternalServerError, "Failed to determine Tenant access to Site, DB error", nil)
		}
	}

	stc, apiErr := common.GetRegisteredSiteClient(in.Logger, in.SCP, site)
	if apiErr != nil {
		return nil, "", apiErr
	}
	return stc, site.ID.String(), nil
}

// CreateUefiSettingsProfileHandler creates a UEFI settings profile at a Site.
type CreateUefiSettingsProfileHandler struct {
	dbSession *cdb.Session
	scp       *sc.ClientPool
}

// NewCreateUefiSettingsProfileHandler returns a CreateUefiSettingsProfileHandler.
func NewCreateUefiSettingsProfileHandler(dbSession *cdb.Session, scp *sc.ClientPool) CreateUefiSettingsProfileHandler {
	return CreateUefiSettingsProfileHandler{
		dbSession: dbSession,
		scp:       scp,
	}
}

// Handle creates a UEFI settings profile at a Site.
func (cusph CreateUefiSettingsProfileHandler) Handle(c echo.Context) error {
	org, dbUser, ctx, logger, handlerSpan := common.SetupHandler("UefiSettingsProfile", "Create", c)
	if handlerSpan != nil {
		defer handlerSpan.End()
	}

	var apiReq model.APIUefiSettingsProfileCreateRequest
	err := c.Bind(&apiReq)
	if err != nil {
		return cutil.NewAPIErrorResponse(c, http.StatusBadRequest, "Failed to parse request data, potentially invalid structure", nil)
	}
	err = apiReq.Validate()
	if err != nil {
		return cutil.NewAPIErrorResponse(c, http.StatusBadRequest, "Error validating UEFI Settings Profile creation request data", err)
	}

	stc, siteID, apiErr := common.AuthorizeProviderSiteForCore(common.AuthorizeProviderSiteForCoreInput{
		Ctx: ctx, Logger: logger, DBSession: cusph.dbSession, SCP: cusph.scp, Org: org, User: dbUser, SiteID: apiReq.SiteID,
	})
	if apiErr != nil {
		return cutil.NewAPIErrorResponse(c, apiErr.Code, apiErr.Message, apiErr.Data)
	}

	coreResp := &corev1.UefiSettingsProfile{}
	apiErr = common.ExecuteCoreGRPC(ctx, stc, corev1.Forge_CreateUefiSettingsProfile_FullMethodName, apiReq.ToProto(), coreResp, siteID)
	if apiErr != nil {
		logAPIError(logger, apiErr, "failed to create UEFI settings profile")
		return cutil.NewAPIErrorResponse(c, apiErr.Code, apiErr.Message, nil)
	}
	var resp model.APIUefiSettingsProfile
	resp.FromProto(coreResp)
	return c.JSON(http.StatusCreated, resp)
}

// GetAllUefiSettingsProfileHandler lists the UEFI settings profiles at a Site.
type GetAllUefiSettingsProfileHandler struct {
	dbSession *cdb.Session
	scp       *sc.ClientPool
}

// NewGetAllUefiSettingsProfileHandler returns a GetAllUefiSettingsProfileHandler.
func NewGetAllUefiSettingsProfileHandler(dbSession *cdb.Session, scp *sc.ClientPool) GetAllUefiSettingsProfileHandler {
	return GetAllUefiSettingsProfileHandler{
		dbSession: dbSession,
		scp:       scp,
	}
}

// Handle lists the UEFI settings profiles at a Site, optionally only those supporting one hardware class.
func (gausph GetAllUefiSettingsProfileHandler) Handle(c echo.Context) error {
	org, dbUser, ctx, logger, handlerSpan := common.SetupHandler("UefiSettingsProfile", "GetAll", c)
	if handlerSpan != nil {
		defer handlerSpan.End()
	}

	var apiReq model.APIUefiSettingsProfileGetAllRequest
	hardwareClasses, present := c.QueryParams()["hardwareClass"]
	if present {
		apiReq.HardwareClass = &hardwareClasses[0]
	}
	err := apiReq.Validate()
	if err != nil {
		return cutil.NewAPIErrorResponse(c, http.StatusBadRequest, "Error validating UEFI Settings Profile retrieval request data", err)
	}

	stc, siteID, apiErr := authorizeUefiSettingsProfileReader(common.AuthorizeProviderSiteForCoreInput{
		Ctx: ctx, Logger: logger, DBSession: gausph.dbSession, SCP: gausph.scp, Org: org, User: dbUser, SiteID: c.QueryParam("siteId"),
	})
	if apiErr != nil {
		return cutil.NewAPIErrorResponse(c, apiErr.Code, apiErr.Message, apiErr.Data)
	}

	coreResp := &corev1.ListUefiSettingsProfilesResponse{}
	apiErr = common.ExecuteCoreGRPC(ctx, stc, corev1.Forge_ListUefiSettingsProfiles_FullMethodName, apiReq.ToProto(), coreResp, siteID)
	if apiErr != nil {
		logAPIError(logger, apiErr, "failed to list UEFI settings profiles")
		return cutil.NewAPIErrorResponse(c, apiErr.Code, apiErr.Message, nil)
	}
	var resp model.APIUefiSettingsProfiles
	resp.FromProto(coreResp.GetProfiles())
	return c.JSON(http.StatusOK, resp)
}

// GetUefiSettingsProfileHandler retrieves a UEFI settings profile at a Site.
type GetUefiSettingsProfileHandler struct {
	dbSession *cdb.Session
	scp       *sc.ClientPool
}

// NewGetUefiSettingsProfileHandler returns a GetUefiSettingsProfileHandler.
func NewGetUefiSettingsProfileHandler(dbSession *cdb.Session, scp *sc.ClientPool) GetUefiSettingsProfileHandler {
	return GetUefiSettingsProfileHandler{
		dbSession: dbSession,
		scp:       scp,
	}
}

// Handle retrieves a UEFI settings profile at a Site.
func (gusph GetUefiSettingsProfileHandler) Handle(c echo.Context) error {
	org, dbUser, ctx, logger, handlerSpan := common.SetupHandler("UefiSettingsProfile", "Get", c)
	if handlerSpan != nil {
		defer handlerSpan.End()
	}

	name := c.Param("name")
	err := model.ValidateUefiSettingsProfileName(name)
	if err != nil {
		return cutil.NewAPIErrorResponse(c, http.StatusBadRequest, "Error validating UEFI Settings Profile retrieval request data", err)
	}

	stc, siteID, apiErr := authorizeUefiSettingsProfileReader(common.AuthorizeProviderSiteForCoreInput{
		Ctx: ctx, Logger: logger, DBSession: gusph.dbSession, SCP: gusph.scp, Org: org, User: dbUser, SiteID: c.QueryParam("siteId"),
	})
	if apiErr != nil {
		return cutil.NewAPIErrorResponse(c, apiErr.Code, apiErr.Message, apiErr.Data)
	}

	coreResp := &corev1.UefiSettingsProfile{}
	coreReq := &corev1.GetUefiSettingsProfileRequest{Name: name}
	apiErr = common.ExecuteCoreGRPC(ctx, stc, corev1.Forge_GetUefiSettingsProfile_FullMethodName, coreReq, coreResp, siteID)
	if apiErr != nil {
		logAPIError(logger, apiErr, "failed to retrieve UEFI settings profile")
		return cutil.NewAPIErrorResponse(c, apiErr.Code, apiErr.Message, nil)
	}
	var resp model.APIUefiSettingsProfile
	resp.FromProto(coreResp)
	return c.JSON(http.StatusOK, resp)
}

// UpdateUefiSettingsProfileHandler replaces the hardware classes and settings of a UEFI settings profile.
type UpdateUefiSettingsProfileHandler struct {
	dbSession *cdb.Session
	scp       *sc.ClientPool
}

// NewUpdateUefiSettingsProfileHandler returns an UpdateUefiSettingsProfileHandler.
func NewUpdateUefiSettingsProfileHandler(dbSession *cdb.Session, scp *sc.ClientPool) UpdateUefiSettingsProfileHandler {
	return UpdateUefiSettingsProfileHandler{
		dbSession: dbSession,
		scp:       scp,
	}
}

// Handle replaces the hardware classes and settings of a UEFI settings profile.
func (uusph UpdateUefiSettingsProfileHandler) Handle(c echo.Context) error {
	org, dbUser, ctx, logger, handlerSpan := common.SetupHandler("UefiSettingsProfile", "Update", c)
	if handlerSpan != nil {
		defer handlerSpan.End()
	}

	var apiReq model.APIUefiSettingsProfileUpdateRequest
	err := c.Bind(&apiReq)
	if err != nil {
		return cutil.NewAPIErrorResponse(c, http.StatusBadRequest, "Failed to parse request data, potentially invalid structure", nil)
	}
	apiReq.Name = c.Param("name")
	err = apiReq.Validate()
	if err != nil {
		return cutil.NewAPIErrorResponse(c, http.StatusBadRequest, "Error validating UEFI Settings Profile update request data", err)
	}

	stc, siteID, apiErr := common.AuthorizeProviderSiteForCore(common.AuthorizeProviderSiteForCoreInput{
		Ctx: ctx, Logger: logger, DBSession: uusph.dbSession, SCP: uusph.scp, Org: org, User: dbUser, SiteID: apiReq.SiteID,
	})
	if apiErr != nil {
		return cutil.NewAPIErrorResponse(c, apiErr.Code, apiErr.Message, apiErr.Data)
	}

	coreResp := &corev1.UefiSettingsProfile{}
	apiErr = common.ExecuteCoreGRPC(ctx, stc, corev1.Forge_UpdateUefiSettingsProfile_FullMethodName, apiReq.ToProto(), coreResp, siteID)
	if apiErr != nil {
		logAPIError(logger, apiErr, "failed to update UEFI settings profile")
		return cutil.NewAPIErrorResponse(c, apiErr.Code, apiErr.Message, nil)
	}
	var resp model.APIUefiSettingsProfile
	resp.FromProto(coreResp)
	return c.JSON(http.StatusOK, resp)
}

// DeleteUefiSettingsProfileHandler deletes a UEFI settings profile at a Site.
type DeleteUefiSettingsProfileHandler struct {
	dbSession *cdb.Session
	scp       *sc.ClientPool
}

// NewDeleteUefiSettingsProfileHandler returns a DeleteUefiSettingsProfileHandler.
func NewDeleteUefiSettingsProfileHandler(dbSession *cdb.Session, scp *sc.ClientPool) DeleteUefiSettingsProfileHandler {
	return DeleteUefiSettingsProfileHandler{
		dbSession: dbSession,
		scp:       scp,
	}
}

// Handle deletes a UEFI settings profile at a Site.
func (dusph DeleteUefiSettingsProfileHandler) Handle(c echo.Context) error {
	org, dbUser, ctx, logger, handlerSpan := common.SetupHandler("UefiSettingsProfile", "Delete", c)
	if handlerSpan != nil {
		defer handlerSpan.End()
	}

	apiReq := model.APIUefiSettingsProfileDeleteRequest{Name: c.Param("name")}
	versions, present := c.QueryParams()["ifVersionMatch"]
	if present {
		apiReq.IfVersionMatch = &versions[0]
	}
	err := apiReq.Validate()
	if err != nil {
		return cutil.NewAPIErrorResponse(c, http.StatusBadRequest, "Error validating UEFI Settings Profile deletion request data", err)
	}

	stc, siteID, apiErr := common.AuthorizeProviderSiteForCore(common.AuthorizeProviderSiteForCoreInput{
		Ctx: ctx, Logger: logger, DBSession: dusph.dbSession, SCP: dusph.scp, Org: org, User: dbUser, SiteID: c.QueryParam("siteId"),
	})
	if apiErr != nil {
		return cutil.NewAPIErrorResponse(c, apiErr.Code, apiErr.Message, apiErr.Data)
	}

	apiErr = common.ExecuteCoreGRPC(ctx, stc, corev1.Forge_DeleteUefiSettingsProfile_FullMethodName, apiReq.ToProto(), nil, siteID)
	if apiErr != nil {
		logAPIError(logger, apiErr, "failed to delete UEFI settings profile")
		return cutil.NewAPIErrorResponse(c, apiErr.Code, apiErr.Message, nil)
	}
	return c.NoContent(http.StatusNoContent)
}
