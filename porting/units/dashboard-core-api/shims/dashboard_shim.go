package dashboard

// Recording shims for the dashboard-core-api unit: exported
// aliases of the unexported originals, installed only into the
// throwaway recording copy (see make-original.sh).

import "9router/proxy/internal/models"

func RecordSanitizeSettings(raw map[string]any) map[string]any {
	return sanitizeSettings(raw)
}

func RecordSanitizeProviderConnection(c *models.ProviderConnection) map[string]any {
	return sanitizeProviderConnection(c)
}

func RecordIsUsageEligibleConnection(c *models.ProviderConnection) bool {
	return isUsageEligibleConnection(c)
}

func RecordUniqueSortedProviders(conns []*models.ProviderConnection) []string {
	return uniqueSortedProviders(conns)
}

func RecordSortProviderConnections(conns []*models.ProviderConnection, sortMode string) {
	sortProviderConnections(conns, sortMode)
}

func RecordParsePositiveIntQuery(v string, fallback int) int {
	return parsePositiveIntQuery(v, fallback)
}

func RecordAPIKeySecretFor(k *models.APIKey, privileged bool) string {
	return apiKeySecretFor(k, privileged)
}

func RecordAPIKeyDisplay(k *models.APIKey) string {
	return apiKeyDisplay(k)
}

func RecordIntOrZero(v *int) int { return intOrZero(v) }

func RecordStringOrEmpty(v *string) string { return stringOrEmpty(v) }

// RecordAccessFromPatterns returns the keyAccess struct as any so
// its JSON shape (field order included) is the original's.
func RecordAccessFromPatterns(patterns []string) any {
	return accessFromPatterns(patterns)
}
