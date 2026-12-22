package db

// Recording shim for the dashboard-core-api unit, installed only
// into the throwaway recording copy (see make-original.sh).

import "9router/proxy/internal/models"

func RecordResolveComboStrategy(combo *models.Combo, s *SettingsData) {
	resolveComboStrategy(combo, s)
}
