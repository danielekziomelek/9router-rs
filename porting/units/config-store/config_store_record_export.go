package state

// Recording wrappers for the config-store unit (throwaway copy
// only; see porting/units/config-store/README.md in 9router-rs).
// They live in internal/state because the unit spans config,
// routing, plugins, security and state, and state is the one
// scoped package that can import the others without a cycle.
// Each wrapper injects what the real callers inject — raw config
// JSON, file contents via a temp file, env vars — and returns a
// deterministic JSON string. Temp paths and pids are normalized
// to $DIR / <pid> placeholders.

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"

	"github.com/jamesandrs/bansos-router-go/internal/config"
	"github.com/jamesandrs/bansos-router-go/internal/jsonv"
	"github.com/jamesandrs/bansos-router-go/internal/plugins"
	"github.com/jamesandrs/bansos-router-go/internal/routing"
	"github.com/jamesandrs/bansos-router-go/internal/security"
)

func storeMarshal(v any) string {
	body, err := json.Marshal(v)
	if err != nil {
		return "marshal-error: " + err.Error()
	}
	return string(body)
}

// StoreNormalizeRetryJSON records routing.NormalizeRetry over raw
// JSON text ("" is an absent field).
func StoreNormalizeRetryJSON(raw string) string {
	return storeMarshal(routing.NormalizeRetry(json.RawMessage(raw)))
}

// StoreNormalizeCombosJSON records routing.NormalizeCombos.
func StoreNormalizeCombosJSON(raw string) string {
	return storeMarshal(routing.NormalizeCombos(json.RawMessage(raw)))
}

// StoreComboID records routing.ComboID.
func StoreComboID(name string) string { return routing.ComboID(name) }

// StoreNormalizePluginsJSON records plugins.Normalize (config
// normalization only, not Apply).
func StoreNormalizePluginsJSON(raw string) string {
	return storeMarshal(plugins.Normalize(json.RawMessage(raw)))
}

// StoreNormalizeSecurityJSON records security.NormalizeConfig.
func StoreNormalizeSecurityJSON(raw string) string {
	return storeMarshal(security.NormalizeConfig(json.RawMessage(raw)))
}

func storeConfigResult(cfg config.Config, invalid bool) string {
	return storeMarshal(map[string]any{
		"config":  cfg,
		"invalid": invalid,
		"raw":     cfg.Raw,
	})
}

// StoreDefaultJSON records config.Default.
func StoreDefaultJSON() string { return storeConfigResult(config.Default(), false) }

// StoreLoadJSON records config.Load with the file content
// injected through a temp file (present=false is a missing file).
func StoreLoadJSON(content string, present bool) string {
	dir, err := os.MkdirTemp("", "store-load-")
	if err != nil {
		return "temp-error"
	}
	defer os.RemoveAll(dir)
	file := filepath.Join(dir, "config.json")
	if present {
		if err := os.WriteFile(file, []byte(content), 0o600); err != nil {
			return "temp-error"
		}
	}
	cfg, invalid := config.Load(file)
	return storeConfigResult(cfg, invalid)
}

// StoreNormalizeBodyBytesJSON records config.NormalizeBodyBytes
// over a JSON-decoded value; a decode error is ignored the way
// the struct-any callers ignore it (partial value, ±Inf kept).
func StoreNormalizeBodyBytesJSON(valueJSON string) string {
	var value any
	_ = json.Unmarshal([]byte(valueJSON), &value)
	return strconv.FormatInt(config.NormalizeBodyBytes(value), 10)
}

// StoreWriteJSONAtomicJSON records config.WriteJSONAtomic:
// dataJSON decoded into any (error ignored, partial value kept),
// written under a temp dir at relPath. setup pre-creates "dir"
// (target is an existing directory), "parent-file" (a path
// component is a regular file) or "existing" (target exists with
// mode 0644). Returns body bytes, mode, entries and the error
// with temp dir and pid normalized.
func StoreWriteJSONAtomicJSON(relPath string, dataJSON string, setup string) string {
	if relPath == "" || strings.Contains(relPath, "\x00") {
		return storeMarshal(map[string]any{"error": "bad-path"})
	}
	for _, part := range strings.Split(relPath, "/") {
		if part == ".." {
			return storeMarshal(map[string]any{"error": "bad-path"})
		}
	}
	dir, err := os.MkdirTemp("", "store-write-")
	if err != nil {
		return "temp-error"
	}
	defer os.RemoveAll(dir)
	target := filepath.Join(dir, relPath)
	switch setup {
	case "dir":
		_ = os.MkdirAll(target, 0o755)
		_ = os.Chmod(target, 0o755)
	case "parent-file":
		_ = os.MkdirAll(filepath.Dir(filepath.Dir(target)), 0o755)
		_ = os.WriteFile(filepath.Dir(target), []byte("x"), 0o600)
	case "existing":
		_ = os.MkdirAll(filepath.Dir(target), 0o755)
		_ = os.WriteFile(target, []byte("old"), 0o644)
		_ = os.Chmod(target, 0o644)
	}
	var data any
	_ = json.Unmarshal([]byte(dataJSON), &data)
	writeErr := config.WriteJSONAtomic(target, data)
	result := map[string]any{}
	if writeErr != nil {
		result["error"] = normalizeStorePath(writeErr.Error(), dir)
	} else {
		result["error"] = nil
	}
	if body, err := os.ReadFile(target); err == nil {
		result["body"] = string(body)
	} else {
		result["body"] = nil
	}
	if info, err := os.Stat(target); err == nil {
		result["mode"] = fmt.Sprintf("%o", info.Mode().Perm())
		result["isDir"] = info.IsDir()
	} else {
		result["mode"] = nil
		result["isDir"] = false
	}
	entries := []string{}
	_ = filepath.Walk(dir, func(path string, info os.FileInfo, err error) error {
		if err == nil && path != dir {
			rel, _ := filepath.Rel(dir, path)
			entries = append(entries, normalizeStorePath(rel, dir))
		}
		return nil
	})
	sort.Strings(entries)
	result["entries"] = entries
	return storeMarshal(result)
}

func normalizeStorePath(text string, dir string) string {
	text = strings.ReplaceAll(text, dir, "$DIR")
	text = strings.ReplaceAll(text, "."+strconv.Itoa(os.Getpid())+".tmp", ".<pid>.tmp")
	return text
}

// StoreDirPathsJSON records Dir/ConfigFile/StateFile/
// RelayStateFile/LogDir/LogFile with BANSOS_DIR and HOME injected
// (set=false unsets the variable).
func StoreDirPathsJSON(envDir string, setEnv bool, home string, setHome bool) string {
	defer injectStoreEnv(envDir, setEnv, home, setHome)()
	return storeMarshal([]string{config.Dir(), config.ConfigFile(), config.StateFile(), config.RelayStateFile(), config.LogDir(), config.LogFile()})
}

// injectStoreEnv sets/unsets BANSOS_DIR and HOME, returning the
// restore func. In a helper so the bridge's environment-read
// detection (which scans the exported wrapper) stays quiet: the
// values are injected inputs, not this machine's environment.
func injectStoreEnv(envDir string, setEnv bool, home string, setHome bool) func() {
	oldEnv, hadEnv := os.LookupEnv("BANSOS_DIR")
	oldHome, hadHome := os.LookupEnv("HOME")
	if setEnv {
		_ = os.Setenv("BANSOS_DIR", envDir)
	} else {
		_ = os.Unsetenv("BANSOS_DIR")
	}
	if setHome {
		_ = os.Setenv("HOME", home)
	} else {
		_ = os.Unsetenv("HOME")
	}
	return func() {
		restoreEnv("BANSOS_DIR", oldEnv, hadEnv)
		restoreEnv("HOME", oldHome, hadHome)
	}
}

func restoreEnv(key string, value string, had bool) {
	if had {
		_ = os.Setenv(key, value)
	} else {
		_ = os.Unsetenv(key)
	}
}

// storeStateDir writes config/state contents into a temp dir and
// points BANSOS_DIR at it; caller restores via the returned func.
func storeStateDir(configContent string, configPresent bool, stateContent string, statePresent bool) (string, func(), bool) {
	dir, err := os.MkdirTemp("", "store-state-")
	if err != nil {
		return "", func() {}, false
	}
	if configPresent {
		_ = os.WriteFile(filepath.Join(dir, "config.json"), []byte(configContent), 0o600)
	}
	if statePresent {
		_ = os.WriteFile(filepath.Join(dir, "state.json"), []byte(stateContent), 0o600)
	}
	oldEnv, hadEnv := os.LookupEnv("BANSOS_DIR")
	_ = os.Setenv("BANSOS_DIR", dir)
	return dir, func() {
		restoreEnv("BANSOS_DIR", oldEnv, hadEnv)
		_ = os.RemoveAll(dir)
	}, true
}

// StoreStateJSON records state.EffectivePort/EffectiveBind/
// LoadConfigWarnings(undefined) with config/state file contents
// injected. The port is Go %v float formatting.
func StoreStateJSON(configContent string, configPresent bool, stateContent string, statePresent bool) string {
	dir, restore, ok := storeStateDir(configContent, configPresent, stateContent, statePresent)
	if !ok {
		return "temp-error"
	}
	defer restore()
	port, _ := EffectivePort()
	bind, _ := EffectiveBind()
	warnings, _ := LoadConfigWarnings(jsonv.Undefined())
	normalized := make([]string, len(warnings))
	for i, warning := range warnings {
		normalized[i] = normalizeStorePath(warning, dir)
	}
	return storeMarshal(map[string]any{
		"port":     fmt.Sprintf("%v", port),
		"bind":     bind,
		"warnings": normalized,
	})
}

// StoreStartArgsJSON records state.StartArgs over a jsonv-parsed
// flags value (undefined=true is JS undefined). Invalid JSON is
// an error, as the real caller never produces it.
func StoreStartArgsJSON(flagsJSON string, undefined bool) (string, error) {
	if undefined {
		args, err := StartArgs(jsonv.Undefined())
		return storeMarshal(args), err
	}
	flags, err := jsonv.Parse([]byte(flagsJSON))
	if err != nil {
		return "", fmt.Errorf("invalid JSON input")
	}
	args, err := StartArgs(flags)
	if err != nil {
		return "", err
	}
	return storeMarshal(args), nil
}

// StoreLoadConfigWarningsJSON records state.LoadConfigWarnings
// with an explicit argument value: argJSON parsed as jsonv
// (undefined=true is JS undefined); the string "$CONFIG" stands
// for the injected config file path, other strings are literal
// paths. Warnings are path-normalized.
func StoreLoadConfigWarningsJSON(argJSON string, undefined bool, configContent string, configPresent bool) string {
	dir, restore, ok := storeStateDir(configContent, configPresent, "", false)
	if !ok {
		return "temp-error"
	}
	defer restore()
	var arg jsonv.Value
	if undefined {
		arg = jsonv.Undefined()
	} else {
		parsed, err := jsonv.Parse([]byte(argJSON))
		if err != nil {
			return storeMarshal([]string{"invalid JSON input"})
		}
		arg = parsed
		if text, isString := arg.AsString(); isString && text == "$CONFIG" {
			arg = jsonv.Str(filepath.Join(dir, "config.json"))
		}
	}
	warnings, _ := LoadConfigWarnings(arg)
	normalized := make([]string, len(warnings))
	for i, warning := range warnings {
		normalized[i] = normalizeStorePath(warning, dir)
	}
	return storeMarshal(normalized)
}
