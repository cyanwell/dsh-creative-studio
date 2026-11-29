# Prompt Workbench Import Schema

The upstream Prompt Workbench folder has no separate sidecar manifest. This crate treats the recognized file inventory below as the import manifest: it requires and validates the two catalog files, then validates the confirmed character files when present. Import is read-only and does not copy assets or source data into this package.

## Required Files

| File | Accepted shape | Validation |
|---|---|---|
| tags_cn.json | { "tags": [entry, ...] } | The array must be non-empty. Every entry requires non-empty zh, en, and cat. |
| styles.json | Array of style objects or strings, or { "styles": [...] } | The array must be non-empty. Object entries require non-empty tag and zh. |

A tag entry may include sub (string), nsfw (boolean, defaults to false), and app with optional hair, eyes, outfit, body, and chest strings. Character entries use cat equal to 角色; other category strings remain ordinary catalog tags. Unknown JSON properties are ignored for forward compatibility.

A style object may include optional desc. A string style is accepted as both its tag and zh. Image paths and previews are not read. Prompt parsing hides NSFW matches by default; callers opt in with show_nsfw.

## Optional Confirmed Character Files

| File | Accepted shape | Validation |
|---|---|---|
| chars_extra.json | Array of catalog entries | Each entry must satisfy the tag-entry schema and use cat equal to 角色. |
| chars_app.json | Object keyed by character en | Every key must match a role entry. Values contain the five appearance strings directly or under an app object. |

Appearance overlays fill a role's appearance only when the role record does not already provide appearance values. This preserves the catalog record as the higher-precedence source.

Other files are ignored. Import succeeds only after both required files parse, validate, and contain records; a missing file, malformed JSON, invalid record, or empty required dataset is returned as a typed error. Until a validated Catalog exists, CatalogState::not_imported() reports counts: null, not an imported empty catalog.

## Repository Boundary

No tags_cn.json, styles.json, chars_app.json, chars_extra.json, character database, screenshot, or thumbnail is bundled here. Users select their own local source folder for import. Tests use small generic fictional records only.
