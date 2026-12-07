//! What the router adds to the two model lists it intercepts: Claude Code's
//! bootstrap and the desktop app's `app_start`. Each takes the body as
//! received and returns the rewritten one, or `None` to pass it unchanged.

use serde_json::{Map, Value};

use crate::config::ModelConfig;

/// The `model_selector_config` surfaces of the desktop app's Code tab, the
/// code page and Claude Code on the web.
pub const SURFACES: [&str; 3] = ["ccd", "code", "cc"];

/// One of [`bootstrap`] and [`app_start`]: the rewritten answer and how many
/// rows it gained, `None` when it gained none.
pub type Augment = fn(&[u8], &[Row]) -> Option<(Vec<u8>, usize)>;

/// One `[[models]]` entry as a picker shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    pub name: String,
    pub description: String,
}

impl Row {
    pub fn from_models(models: &[ModelConfig]) -> Vec<Row> {
        models
            .iter()
            .map(|model| Row {
                id: model.id.clone(),
                name: model
                    .display_name
                    .clone()
                    .unwrap_or_else(|| model.id.clone()),
                description: format!("{} via anthroxy", model.backend),
            })
            .collect()
    }
}

/// `GET /api/claude_cli/bootstrap`: `rows` appended to
/// `additional_model_options`.
pub fn bootstrap(body: &[u8], rows: &[Row]) -> Option<(Vec<u8>, usize)> {
    let mut document: Map<String, Value> = serde_json::from_slice(body).ok()?;
    let options = document
        .entry("additional_model_options")
        .or_insert(Value::Null);
    if options.is_null() {
        *options = Value::Array(Vec::new());
    }
    let options = options.as_array_mut()?;
    let added = append(options, "model", rows, |row| {
        serde_json::json!({
            "model": row.id,
            "name": row.name,
            "description": row.description,
        })
    });
    (!added.is_empty()).then(|| {
        (
            serde_json::to_vec(&document).expect("serializes"),
            added.len(),
        )
    })
}

/// `GET /edge-api/bootstrap/<org>/app_start`: `rows` appended to each of
/// [`SURFACES`] in `model_selector_config`.
pub fn app_start(body: &[u8], rows: &[Row]) -> Option<(Vec<u8>, usize)> {
    let mut document: Map<String, Value> = serde_json::from_slice(body).ok()?;
    let surfaces = document.get_mut("model_selector_config")?.as_array_mut()?;
    // A row goes into every code surface; it counts once.
    let mut added = std::collections::BTreeSet::new();
    for surface in surfaces {
        let code = surface
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|id| SURFACES.contains(&id));
        if !code {
            continue;
        }
        let Some(models) = surface.get_mut("models").and_then(Value::as_array_mut) else {
            continue;
        };
        let Some(Value::Object(first)) = models.first().cloned() else {
            continue;
        };
        added.extend(append(models, "id", rows, |row| {
            let mut copy = first.clone();
            for (key, value) in [
                ("id", &row.id),
                ("name", &row.name),
                ("short_name", &row.name),
                ("description", &row.description),
            ] {
                copy.insert(key.to_owned(), Value::String(value.clone()));
            }
            Value::Object(copy)
        }));
    }
    (!added.is_empty()).then(|| {
        (
            serde_json::to_vec(&document).expect("serializes"),
            added.len(),
        )
    })
}

/// Appends `make(row)` for each of `rows` whose id no entry of `list` holds
/// under `key`; returns the ids it appended.
fn append<'r>(
    list: &mut Vec<Value>,
    key: &str,
    rows: &'r [Row],
    make: impl Fn(&Row) -> Value,
) -> Vec<&'r str> {
    let mut added = Vec::new();
    for row in rows {
        let listed = list
            .iter()
            .any(|entry| entry.get(key).and_then(Value::as_str) == Some(row.id.as_str()));
        if !listed {
            list.push(make(row));
            added.push(row.id.as_str());
        }
    }
    added
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rows() -> Vec<Row> {
        vec![Row {
            id: "local-qwen".to_owned(),
            name: "Qwen (local)".to_owned(),
            description: "mac via anthroxy".to_owned(),
        }]
    }

    fn rewrite(f: Augment, body: &Value) -> Option<Value> {
        f(body.to_string().as_bytes(), &rows()).map(|(b, _)| serde_json::from_slice(&b).unwrap())
    }

    #[test]
    fn rows_name_a_model_by_its_display_name_and_backend() {
        let models: Vec<ModelConfig> = toml::from_str::<toml::Value>(
            "[[m]]\nid = \"a\"\nbackend = \"mac\"\ndisplay_name = \"A\"\n[[m]]\nid = \"b\"\nbackend = \"mac\"\n",
        )
        .unwrap()["m"]
            .clone()
            .try_into()
            .unwrap();
        let rows = Row::from_models(&models);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].id.as_str(), rows[0].name.as_str()), ("a", "A"));
        assert_eq!(rows[1].name, "b", "the id when there is no display name");
        assert!(
            rows[0].description.contains("mac"),
            "{}",
            rows[0].description
        );
    }

    #[test]
    fn bootstrap_appends_to_the_options_and_keeps_the_rest() {
        let body = json!({
            "client_data": {"x": 1},
            "additional_model_options": [{"model": "claude-x", "name": "X", "description": "d"}]
        });
        let out = rewrite(bootstrap, &body).unwrap();
        assert_eq!(out["client_data"], json!({"x": 1}));
        assert_eq!(
            out["additional_model_options"],
            json!([
                {"model": "claude-x", "name": "X", "description": "d"},
                {"model": "local-qwen", "name": "Qwen (local)", "description": "mac via anthroxy"}
            ])
        );
    }

    #[test]
    fn bootstrap_creates_a_missing_or_null_list() {
        for body in [json!({"a": 1}), json!({"additional_model_options": null})] {
            let out = rewrite(bootstrap, &body).unwrap();
            assert_eq!(out["additional_model_options"][0]["model"], "local-qwen");
        }
    }

    #[test]
    fn bootstrap_passes_an_unexpected_shape_and_a_listed_id_through() {
        for body in [
            json!([1, 2]),
            json!({"additional_model_options": "x"}),
            json!({"additional_model_options": [{"model": "local-qwen"}]}),
        ] {
            assert_eq!(rewrite(bootstrap, &body), None, "{body}");
        }
        assert_eq!(bootstrap(b"not json", &rows()), None);
    }

    #[test]
    fn app_start_copies_the_first_row_of_each_code_surface() {
        let first = json!({
            "id": "claude-opus", "name": "Opus", "short_name": "Opus",
            "description": "big", "section": "main", "thinking": {"default": true}
        });
        let body = json!({
            "account": {"uuid": "u"},
            "model_selector_config": [
                {"id": "chat", "models": [first]},
                {"id": "ccd", "models": [first], "settings_vocabulary": {}},
                {"id": "code", "models": [first]},
                {"id": "cc", "models": []}
            ]
        });
        let out = rewrite(app_start, &body).unwrap();
        let surfaces = out["model_selector_config"].as_array().unwrap();
        assert_eq!(
            surfaces[0]["models"].as_array().unwrap().len(),
            1,
            "chat untouched"
        );
        for surface in &surfaces[1..3] {
            let added = &surface["models"][1];
            assert_eq!(added["id"], "local-qwen");
            assert_eq!(added["name"], "Qwen (local)");
            assert_eq!(added["short_name"], "Qwen (local)");
            assert_eq!(added["description"], "mac via anthroxy");
            assert_eq!(added["section"], "main", "the rest is the first row's");
            assert_eq!(added["thinking"], json!({"default": true}));
        }
        assert_eq!(surfaces[1]["settings_vocabulary"], json!({}));
        assert!(
            surfaces[3]["models"].as_array().unwrap().is_empty(),
            "no row to copy"
        );
        assert_eq!(out["account"], json!({"uuid": "u"}));
    }

    #[test]
    fn a_row_added_to_several_surfaces_counts_once() {
        let first = json!({"id": "claude-opus", "name": "Opus"});
        let body = json!({"model_selector_config": [
            {"id": "ccd", "models": [first]},
            {"id": "code", "models": [first]},
            {"id": "cc", "models": [first]}
        ]});
        let (_, added) = app_start(body.to_string().as_bytes(), &rows()).unwrap();
        assert_eq!(added, rows().len());
    }

    #[test]
    fn app_start_passes_an_unexpected_shape_and_a_listed_id_through() {
        let listed = json!({"id": "local-qwen", "name": "already"});
        for body in [
            json!({"model_selector_config": {"id": "ccd"}}),
            json!({"other": 1}),
            json!({"model_selector_config": [{"id": "ccd", "models": [listed]}]}),
        ] {
            assert_eq!(rewrite(app_start, &body), None, "{body}");
        }
    }
}
