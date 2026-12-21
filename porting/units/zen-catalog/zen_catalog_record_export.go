package upstreams

// Recording scaffolding for 9router-rs unit 3 (rust-anything). This file
// exists only in a throwaway copy of bansos-router-go: the catalog
// functions take jsonv.Value, whose unexported fields JSON cannot carry,
// so they cannot be bridged directly. Each wrapper calls the real
// original; JSON text parameters are how synthetic catalogs cross the
// bridge. An empty string parameter is jsonv.Undefined (absent index
// entry / failed index fetch); unparseable JSON is a scaffolding error
// ("invalid JSON input"), except in ZenClassifyCatalogJSON where it
// mirrors FetchCatalog's unreachable/malformed result ("null").

import (
	"errors"

	"github.com/jamesandrs/bansos-router-go/internal/jsonv"
)

var errInvalidJSONInput = errors.New("invalid JSON input")

func parseOrUndefined(s string) (jsonv.Value, error) {
	if s == "" {
		return jsonv.Undefined(), nil
	}
	v, err := jsonv.Parse([]byte(s))
	if err != nil {
		return jsonv.Null(), errInvalidJSONInput
	}
	return v, nil
}

// ZenEntryIsFreeJSON records ZenEntryIsFree.
func ZenEntryIsFreeJSON(entryJSON string, indexedJSON string) (bool, error) {
	entry, err := parseOrUndefined(entryJSON)
	if err != nil {
		return false, err
	}
	indexed, err := parseOrUndefined(indexedJSON)
	if err != nil {
		return false, err
	}
	return ZenEntryIsFree(entry, indexed)
}

// ZenModelFromIndexJSON records ZenModelFromIndex; the result is the
// model object's jsonv serialization (cost first, member order kept).
func ZenModelFromIndexJSON(id string, modelJSON string) (string, error) {
	m, err := parseOrUndefined(modelJSON)
	if err != nil {
		return "", err
	}
	def, err := ZenModelFromIndex(id, m)
	if err != nil {
		return "", err
	}
	return def.String(), nil
}

// ZenEntryToIndexJSON records zenEntryToIndex (listing merged over the
// models.dev index entry; absent fields stay undefined).
func ZenEntryToIndexJSON(entryJSON string, indexedJSON string) (string, error) {
	entry, err := parseOrUndefined(entryJSON)
	if err != nil {
		return "", err
	}
	indexed, err := parseOrUndefined(indexedJSON)
	if err != nil {
		return "", err
	}
	return zenEntryToIndex(entry, indexed).String(), nil
}

// ZenListingModalitiesJSON records zenListingModalities.
func ZenListingModalitiesJSON(entryJSON string) (string, error) {
	entry, err := parseOrUndefined(entryJSON)
	if err != nil {
		return "", err
	}
	inputs := zenListingModalities(entry)
	items := make([]jsonv.Value, len(inputs))
	for i, s := range inputs {
		items[i] = jsonv.Str(s)
	}
	return jsonv.Array(items...).String(), nil
}

// ZenSeedModelsJSON records zenSeedModels (the pinned Zen seed catalog).
func ZenSeedModelsJSON() string {
	models := zenSeedModels()
	items := make([]jsonv.Value, len(models))
	for i, m := range models {
		items[i] = m.ToJSONV()
	}
	return jsonv.Array(items...).String()
}

// ZenClassifyCatalogJSON records FetchCatalog's pure classification
// loop: listing entries filtered to free chat models, merged over the
// models.dev index, as ModelDef objects. "null" is FetchCatalog's
// ok=false (unreachable listing, malformed index, no entries, or
// nothing kept). An empty indexJSON is a failed index fetch
// (indexed = undefined), which FetchCatalog tolerates.
func ZenClassifyCatalogJSON(listingJSON string, indexJSON string) string {
	listing, err := jsonv.Parse([]byte(listingJSON))
	if err != nil {
		return "null"
	}
	indexed := jsonv.Undefined()
	if indexJSON != "" {
		indexed, err = jsonv.Parse([]byte(indexJSON))
		if err != nil {
			return "null"
		}
	}
	entries := []jsonv.Value{}
	for _, entry := range jArray(listing, "data") {
		if jString(entry, "id") != "" {
			entries = append(entries, entry)
		}
	}
	if len(entries) == 0 {
		return "null"
	}
	kept := []jsonv.Value{}
	for _, entry := range entries {
		id := jString(entry, "id")
		if typ := optProp(entry, "type"); !isNullish(typ) {
			if s, _ := typ.AsString(); s != "chat" {
				continue
			}
		}
		fromIndex := optProp(indexed, id)
		if jString(fromIndex, "status") == "deprecated" {
			continue
		}
		if free, err := ZenEntryIsFree(entry, fromIndex); err != nil || !free {
			continue
		}
		def, err := ZenModelFromIndex(id, zenEntryToIndex(entry, fromIndex))
		if err != nil {
			continue
		}
		kept = append(kept, ModelDefFromJSONV(def).ToJSONV())
	}
	if len(kept) == 0 {
		return "null"
	}
	return jsonv.Array(kept...).String()
}
