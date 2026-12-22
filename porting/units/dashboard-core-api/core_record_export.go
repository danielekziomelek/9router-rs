// Recording wrappers for the dashboard-core-api unit, installed
// only into the throwaway recording copy (see make-original.sh
// in the unit) as part of package handlers — the suggested-model
// filters live here, and the settings/connection originals are
// reached through shims in their own packages. Each export
// takes a state JSON string and returns a JSON string, mirroring
// the dashboard-read unit's wrapper style.
//
// Canonical form: encoding/json/v2 marshals Go maps in randomized
// key order, so map-shaped results are returned canonicalized
// (object keys sorted recursively, numbers/strings exactly as
// json/v2 marshals them). Struct-shaped results additionally
// carry their exact raw marshal in a "raw" field, preserving
// declaration field order as evidence.
package handlers

import (
	json "encoding/json/v2"
	"sort"
	"strings"

	"9router/proxy/internal/db"
	"9router/proxy/internal/handlers/dashboard"
	"9router/proxy/internal/healthz"
	"9router/proxy/internal/models"
	"9router/proxy/internal/providers"
	"9router/proxy/internal/updater"
)

const badState = `{"error":"bad state"}`

// canonical renders v as JSON with object keys sorted at every
// depth. The value first round-trips through json/v2 marshal +
// unmarshal into any, so struct tags/omitempty and float64
// number semantics are the original's.
func canonical(v any) string {
	raw, err := json.Marshal(v)
	if err != nil {
		return badState
	}
	var generic any
	if err := json.Unmarshal(raw, &generic); err != nil {
		return badState
	}
	var b strings.Builder
	writeCanonical(&b, generic)
	return b.String()
}

func writeCanonical(b *strings.Builder, v any) {
	switch t := v.(type) {
	case map[string]any:
		keys := make([]string, 0, len(t))
		for k := range t {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		b.WriteByte('{')
		for i, k := range keys {
			if i > 0 {
				b.WriteByte(',')
			}
			kb, _ := json.Marshal(k)
			b.Write(kb)
			b.WriteByte(':')
			writeCanonical(b, t[k])
		}
		b.WriteByte('}')
	case []any:
		b.WriteByte('[')
		for i, item := range t {
			if i > 0 {
				b.WriteByte(',')
			}
			writeCanonical(b, item)
		}
		b.WriteByte(']')
	default:
		raw, _ := json.Marshal(v)
		b.Write(raw)
	}
}

// rawMarshal is the exact json/v2 marshal of a struct-shaped
// value (declaration field order), or nil if it cannot marshal.
func rawMarshal(v any) any {
	raw, err := json.Marshal(v)
	if err != nil {
		return nil
	}
	return string(raw)
}

func decode(state string, v any) bool {
	return json.Unmarshal([]byte(state), v) == nil
}

// CoreSettingsJSON records sanitizeSettings over a raw settings
// object (or null). Secret keys are stripped, hasPassword is
// derived, and the navVisibility/displayCurrency/whitelabel
// sub-sanitizers drop or normalize invalid values.
func CoreSettingsJSON(state string) string {
	var raw map[string]any
	if !decode(state, &raw) {
		return badState
	}
	return canonical(dashboard.RecordSanitizeSettings(raw))
}

// CoreConnectionJSON records sanitizeProviderConnection over one
// models.ProviderConnection row (data is the stored JSON blob
// string). Time-dependent fields (expiryStatus, cooldown-driven
// effectiveStatus) are recorded with far-past/far-future dates.
func CoreConnectionJSON(state string) string {
	var c models.ProviderConnection
	if !decode(state, &c) {
		return badState
	}
	out := dashboard.RecordSanitizeProviderConnection(&c)
	// The lastError object flattening embeds json.Marshal(map),
	// whose key order is randomized; canonicalize that embedded
	// string the same way the outer result is canonicalized, or
	// the recording is not replayable.
	if text, ok := out["lastError"].(string); ok && strings.HasPrefix(text, "{") {
		var embedded map[string]any
		if json.Unmarshal([]byte(text), &embedded) == nil && embedded != nil {
			out["lastError"] = canonical(embedded)
		}
	}
	return canonical(out)
}

// CoreCatalogJSON records the registry entry for one provider id
// exactly as stored in providers.ProviderRegistry (no catalog
// modelPrefix backfill), plus its category label/section and
// the published alias GetProviderAlias resolves.
func CoreCatalogJSON(state string) string {
	var in struct {
		ID string `json:"id"`
	}
	if !decode(state, &in) {
		return badState
	}
	meta, found := providers.ProviderRegistry[in.ID]
	out := map[string]any{
		"found":        found,
		"meta":         nil,
		"raw":          nil,
		"categoryLabel": nil,
		"section":      nil,
		"isNoAuth":     providers.IsNoAuthMeta(in.ID),
		"isChat":       providers.IsChatMeta(in.ID),
		"modelPrefix":  providers.GetProviderAlias(in.ID),
	}
	if found {
		out["meta"] = meta
		out["raw"] = rawMarshal(meta)
		out["categoryLabel"] = providers.GetCategoryLabel(meta.Category)
		out["section"] = string(providers.SectionCategory(meta.Category))
	}
	return canonical(out)
}

// CoreCatalogConstantsJSON records the catalog constants: the
// category order list, GetCategoryLabel for every category (plus
// the folded "free", empty and unknown spellings and the state's
// category), ServiceKindLabels, the full
// ReservedProviderPrefixes list, and NoAuthProviders filtered
// wrapper-side to this port's two provider ids (opencode,
// kilocode) with the unfiltered total for scale.
func CoreCatalogConstantsJSON(state string) string {
	var in struct {
		Category string `json:"category"`
	}
	if !decode(state, &in) {
		return badState
	}
	order := make([]string, 0, len(providers.CategoryOrder))
	for _, cat := range providers.CategoryOrder {
		order = append(order, string(cat))
	}
	labels := map[string]any{}
	for _, cat := range []string{
		"custom", "oauth", "freeTier", "free", "apikey", "webCookie",
		"", "bogus", "FREE", in.Category,
	} {
		labels[cat] = providers.GetCategoryLabel(providers.Category(cat))
	}
	noAuth := providers.NoAuthProviders()
	filtered := []providers.ProviderMeta{}
	filteredRaw := []any{}
	for _, meta := range noAuth {
		if meta.ID == "opencode" || meta.ID == "kilocode" {
			filtered = append(filtered, meta)
			filteredRaw = append(filteredRaw, rawMarshal(meta))
		}
	}
	return canonical(map[string]any{
		"categoryOrder":    order,
		"categoryLabels":   labels,
		"serviceKindLabels": providers.ServiceKindLabels(),
		"reservedPrefixes": providers.ReservedProviderPrefixes(),
		"noAuthFiltered":   filtered,
		"noAuthFilteredRaw": filteredRaw,
		"noAuthTotal":      len(noAuth),
	})
}

// CoreComboJSON records resolveComboStrategy plus the
// models.Combo JSON marshal shape. Settings is null (no settings
// row) or the two strategy fields of db.SettingsData.
func CoreComboJSON(state string) string {
	var in struct {
		Combo    models.Combo `json:"combo"`
		Settings *struct {
			ComboStrategy   string                      `json:"comboStrategy"`
			ComboStrategies map[string]db.ComboStrategy `json:"comboStrategies"`
		} `json:"settings"`
	}
	if !decode(state, &in) {
		return badState
	}
	var settings *db.SettingsData
	if in.Settings != nil {
		settings = &db.SettingsData{
			ComboStrategy:   in.Settings.ComboStrategy,
			ComboStrategies: in.Settings.ComboStrategies,
		}
	}
	combo := in.Combo
	db.RecordResolveComboStrategy(&combo, settings)
	return canonical(map[string]any{
		"combo": combo,
		"raw":   rawMarshal(combo),
	})
}

// CoreClientJSON records the providers/client helpers from
// connections.go: isUsageEligibleConnection per connection,
// uniqueSortedProviders, sortProviderConnections (as ordered
// [id, provider, priority, name] tuples; sortMode is recorded
// because the original ignores it), and parsePositiveIntQuery
// per query.
func CoreClientJSON(state string) string {
	var in struct {
		Connections []*models.ProviderConnection `json:"connections"`
		SortMode    string                       `json:"sortMode"`
		Queries     []struct {
			V        string `json:"v"`
			Fallback int    `json:"fallback"`
		} `json:"queries"`
	}
	if !decode(state, &in) {
		return badState
	}
	eligible := make([]bool, 0, len(in.Connections))
	for _, c := range in.Connections {
		eligible = append(eligible, dashboard.RecordIsUsageEligibleConnection(c))
	}
	unique := dashboard.RecordUniqueSortedProviders(in.Connections)
	sorted := make([]*models.ProviderConnection, len(in.Connections))
	copy(sorted, in.Connections)
	dashboard.RecordSortProviderConnections(sorted, in.SortMode)
	tuples := make([]any, 0, len(sorted))
	for _, c := range sorted {
		var priority, name any
		if c.Priority != nil {
			priority = *c.Priority
		}
		if c.Name != nil {
			name = *c.Name
		}
		tuples = append(tuples, []any{c.ID, c.Provider, priority, name})
	}
	parsed := make([]int, 0, len(in.Queries))
	for _, q := range in.Queries {
		parsed = append(parsed, dashboard.RecordParsePositiveIntQuery(q.V, q.Fallback))
	}
	return canonical(map[string]any{
		"eligible":        eligible,
		"uniqueProviders": unique,
		"sorted":          tuples,
		"parsedQueries":   parsed,
	})
}

// CoreSuggestedJSON records the suggested-models filters
// filterOpencodeFree and filterOpenRouterFree over one model
// list (the upstream catalog payload shape).
func CoreSuggestedJSON(state string) string {
	var in struct {
		Models []map[string]any `json:"models"`
	}
	if !decode(state, &in) {
		return badState
	}
	opencode := filterOpencodeFree(in.Models)
	openrouter := filterOpenRouterFree(in.Models)
	return canonical(map[string]any{
		"opencode":       opencode,
		"opencodeRaw":    rawMarshal(opencode),
		"openrouter":     openrouter,
		"openrouterRaw":  rawMarshal(openrouter),
	})
}

// CoreShapesJSON records the empty/read shapes: the /api/keys
// list (empty, plus one synthetic entry built with the handler's
// exact map literal and helpers), /api/provider-nodes
// {nodes: []}, /api/notifications {events: [], unread: 0} (plus
// one synthetic TrustEvent marshal), the version UpdateInfo
// shape (synthetic from state, and GetCachedInfo with volatile
// fields normalized to placeholders), and the /health body
// {status, stall} exactly as healthz.HealthBody renders it.
func CoreShapesJSON(state string) string {
	var in struct {
		Key            models.APIKey      `json:"key"`
		Privileged     bool               `json:"privileged"`
		AccessPatterns []string           `json:"accessPatterns"`
		UsedTokens     int                `json:"usedTokens"`
		UpdateInfo     *updater.UpdateInfo `json:"updateInfo"`
		TrustEvent     *db.TrustEvent     `json:"trustEvent"`
	}
	if !decode(state, &in) {
		return badState
	}
	k := &in.Key
	access := dashboard.RecordAccessFromPatterns(in.AccessPatterns)
	// The handler's exact entry literal (apikeys.go
	// HandleGetApiKeys), with usage[k.ID] injected as usedTokens.
	entry := map[string]any{
		"access":                   access,
		"id":                       k.ID,
		"key":                      dashboard.RecordAPIKeySecretFor(k, in.Privileged),
		"keyDisplay":               dashboard.RecordAPIKeyDisplay(k),
		"name":                     k.Name,
		"machineId":                k.MachineID,
		"isActive":                 k.IsActive,
		"createdAt":                k.CreatedAt,
		"rateLimitRpm":             dashboard.RecordIntOrZero(k.RateLimitRPM),
		"rateLimitTpm":             dashboard.RecordIntOrZero(k.RateLimitTPM),
		"rateLimitConcurrency":     dashboard.RecordIntOrZero(k.RateLimitConcurrency),
		"rateLimitRph":             dashboard.RecordIntOrZero(k.RateLimitRPH),
		"rateLimitRpd":             dashboard.RecordIntOrZero(k.RateLimitRPD),
		"tokenQuota":               dashboard.RecordIntOrZero(k.TokenQuota),
		"queueTimeoutMs":           dashboard.RecordIntOrZero(k.QueueTimeoutMs),
		"limitMicros":              k.LimitMicros,
		"limitTokens":              k.LimitTokens,
		"budgetPeriod":             k.BudgetPeriod,
		"alertPct":                 k.AlertPct,
		"hardCutoff":               k.HardCutoff,
		"planId":                   dashboard.RecordStringOrEmpty(k.PlanID),
		"maxBudgetPerSession":      k.MaxBudgetPerSession,
		"maxIterations":            k.MaxIterations,
		"requireSessionID":         k.RequireSessionID,
		"tempBudgetIncreaseMicros": k.TempBudgetIncreaseMicros,
		"tempBudgetExpiry":         k.TempBudgetExpiry,
		"contextLimit":             dashboard.RecordIntOrZero(k.ContextLimit),
		"expiresAt":                dashboard.RecordStringOrEmpty(k.ExpiresAt),
		"lastUsedAt":               dashboard.RecordStringOrEmpty(k.LastUsedAt),
		"usedCount":                dashboard.RecordIntOrZero(k.UsedCount),
		"metadata":                 dashboard.RecordStringOrEmpty(k.Metadata),
		"note":                     dashboard.RecordStringOrEmpty(k.Note),
		"usedTokens":               in.UsedTokens,
	}
	cached := updater.GetCachedInfo()
	normalized := *cached
	normalized.CheckedAt = "<checkedAt>"
	normalized.GoVersion = "<goVersion>"
	normalized.OS = "<os>"
	normalized.Arch = "<arch>"
	healthRaw := string(healthz.HealthBody())
	var health any
	_ = json.Unmarshal([]byte(healthRaw), &health)
	out := map[string]any{
		"keysEmpty":       []any{},
		"keyEntry":        entry,
		"keyAccessRaw":    rawMarshal(access),
		"providerNodes":   map[string]any{"nodes": []any{}},
		"notifications":   map[string]any{"events": []db.TrustEvent{}, "unread": 0},
		"trustEvent":      in.TrustEvent,
		"trustEventRaw":   nil,
		"version":         in.UpdateInfo,
		"versionRaw":      nil,
		"versionCached":   normalized,
		"versionCachedRaw": rawMarshal(normalized),
		"health":          health,
		"healthRaw":       healthRaw,
	}
	if in.TrustEvent != nil {
		out["trustEventRaw"] = rawMarshal(in.TrustEvent)
	}
	if in.UpdateInfo != nil {
		out["versionRaw"] = rawMarshal(in.UpdateInfo)
	}
	return canonical(out)
}
