//! Anki note creation over AnkiConnect, the desktop counterpart of
//! `AnkiDroidClient.kt` / `AnkiNote.kt`.
//!
//! AnkiConnect speaks the same JSON shape as Anki's collection layer, so the
//! card fields (Word/Phonetic/RawEntry/Audio/...) are kept identical to the
//! Android app; only the transport differs (HTTP JSON instead of a content
//! provider).

mod extract;
mod note;
mod style;

pub use extract::{DictEntry, extract as extract_entry};
pub use note::{EntryGroup, Field, NoteFields, build_multi, detect_lang, highlight_context};
pub use style::{AnkiStyle, FontSize, Template, base_template};

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::{Error, Result, http};

pub const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:8765";
pub const NOTE_TYPE_NAME: &str = "EasyDict";
pub const ANKI_CONNECT_VERSION: u32 = 6;

/// Fields of the bundled EasyDict note type. The note type is created on first
/// use when Anki does not have it (the Android app imports `EasyDict.apkg`).
pub const NOTE_FIELDS: &[&str] = &[
    "Word", "Phonetic", "RawEntry", "Audio", "Image", "Source", "SourceId", "Context", "Lang",
];

#[derive(Debug, Clone)]
pub struct Note {
    pub deck: String,
    pub model: String,
    pub fields: BTreeMap<String, String>,
    pub tags: Vec<String>,
    pub allow_duplicate: bool,
}

impl Note {
    pub fn new(deck: impl Into<String>, model: impl Into<String>, fields: BTreeMap<String, String>) -> Self {
        Self {
            deck: deck.into(),
            model: model.into(),
            fields,
            tags: vec!["easydict".into()],
            allow_duplicate: false,
        }
    }

    fn to_value(&self) -> Value {
        json!({
            "deckName": self.deck,
            "modelName": self.model,
            "fields": self.fields,
            "tags": self.tags,
            "options": {
                "allowDuplicate": self.allow_duplicate,
                "duplicateScope": "deck",
            }
        })
    }
}

#[derive(Debug, Clone)]
struct SyncedModel {
    model: String,
    style: AnkiStyle,
    fields: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Client {
    endpoint: String,
    proxy: Option<String>,
    synced: Arc<Mutex<Option<SyncedModel>>>,
}

impl Client {
    pub fn new(endpoint: impl Into<String>, proxy: Option<&str>) -> Self {
        Self {
            endpoint: endpoint.into().trim_end_matches('/').to_string(),
            proxy: proxy.map(str::to_string),
            synced: Arc::new(Mutex::new(None)),
        }
    }

    /// Drop the cached note-type layout so the next `ensure_model_with_style`
    /// verifies against Anki again.
    pub fn invalidate_synced_model(&self) {
        if let Ok(mut g) = self.synced.lock() { *g = None; }
    }

    pub fn endpoint(&self) -> &str { &self.endpoint }

    /// Invoke one AnkiConnect action. `error` in the response is surfaced as-is.
    pub fn call(&self, action: &str, params: Option<Value>) -> Result<Value> {
        let mut payload = json!({ "action": action, "version": ANKI_CONNECT_VERSION });
        if let Some(params) = params {
            payload["params"] = params;
        }
        let (status, body) = http::post_json(
            &self.endpoint,
            &payload,
            &[],
            self.proxy.as_deref(),
            Duration::from_secs(5),
            Duration::from_secs(30),
        )?;
        if !(200..300).contains(&status) {
            return Err(Error::Anki(format!(
                "HTTP {status} {}",
                http::json_error_message(&body)
            )));
        }
        let reply: Value = serde_json::from_slice(&body)
            .map_err(|e| Error::Anki(format!("invalid AnkiConnect reply: {e}")))?;
        if let Some(err) = reply["error"].as_str().filter(|s| !s.is_empty()) {
            return Err(Error::Anki(err.to_string()));
        }
        if reply.get("result").is_none() {
            return Err(Error::Anki("response has no result".into()));
        }
        Ok(reply["result"].clone())
    }

    pub fn version(&self) -> Result<u32> {
        Ok(self.call("version", None)?.as_u64().unwrap_or(0) as u32)
    }

    pub fn deck_names(&self) -> Result<Vec<String>> { strings(self.call("deckNames", None)?) }

    pub fn model_names(&self) -> Result<Vec<String>> { strings(self.call("modelNames", None)?) }

    pub fn model_field_names(&self, model: &str) -> Result<Vec<String>> {
        strings(self.call("modelFieldNames", Some(json!({ "modelName": model })))?)
    }

    pub fn create_deck(&self, deck: &str) -> Result<u64> {
        Ok(self.call("createDeck", Some(json!({ "deck": deck })))?.as_u64().unwrap_or(0))
    }

    /// Create the EasyDict note type from the bundled apkg template with the
    /// user's style transforms applied, then return the fields in Anki's order.
    pub fn create_model(&self, model: &str) -> Result<Vec<String>> {
        self.create_model_with_style(model, &AnkiStyle::default())
    }

    pub fn create_model_with_style(&self, model: &str, style: &AnkiStyle) -> Result<Vec<String>> {
        let template = style.template();
        let mut templates = serde_json::Map::new();
        templates.insert(
            template.name.clone(),
            json!({ "Front": template.qfmt, "Back": template.afmt }),
        );
        self.call("createModel", Some(json!({
            "modelName": model,
            "inOrderFields": NOTE_FIELDS,
            "css": template.css,
            "isCloze": false,
            "cardTemplates": [{
                "Name": template.name,
                "Front": template.qfmt,
                "Back": template.afmt
            }]
        })))?;
        self.model_field_names(model)
    }

    /// Returns the model's field order, creating the note type when missing.
    pub fn ensure_model(&self, model: &str) -> Result<Vec<String>> {
        self.ensure_model_with_style(model, &AnkiStyle::default())
    }

    /// Ensure the note type exists and its card template/CSS match the current
    /// style, mirroring `AnkiDroidClient.syncLayout`. Successful syncs are
    /// memoized per (model, style) so every added note doesn't pay four extra
    /// AnkiConnect round-trips; settings changes/endpoint changes create a new
    /// client, and `invalidate_synced_model` forces a re-check after failures.
    pub fn ensure_model_with_style(&self, model: &str, style: &AnkiStyle) -> Result<Vec<String>> {
        if let Ok(guard) = self.synced.lock() {
            if let Some(s) = guard.as_ref() {
                if s.model == model && s.style == *style {
                    return Ok(s.fields.clone());
                }
            }
        }
        if !self.model_names()?.iter().any(|m| m == model) {
            let fields = self.create_model_with_style(model, style)?;
            if let Ok(mut g) = self.synced.lock() {
                *g = Some(SyncedModel { model: model.to_string(), style: style.clone(), fields: fields.clone() });
            }
            return Ok(fields);
        }
        let template = style.template();
        let model_templates = self.call("modelTemplates", Some(json!({ "modelName": model })))?;
        // `modelTemplates` returns { "<model>": { "<card>": { "Front", "Back" } } };
        // tolerate a direct card map as well for older AnkiConnect builds.
        let card_map = model_templates
            .get(model)
            .and_then(Value::as_object)
            .or_else(|| model_templates.as_object())
            .and_then(|outer| {
                if outer.contains_key(&template.name) {
                    Some(outer)
                } else {
                    outer.values().find_map(Value::as_object)
                }
            });
        let current_card = card_map
            .and_then(|cards| cards.get(&template.name))
            .or_else(|| card_map.and_then(|cards| cards.values().next()));
        let templates_match = current_card
            .map(|card| {
                card.get("Front").and_then(Value::as_str) == Some(template.qfmt.as_str())
                    && card.get("Back").and_then(Value::as_str) == Some(template.afmt.as_str())
            })
            .unwrap_or(false);
        if !templates_match {
            let mut templates = serde_json::Map::new();
            templates.insert(
                template.name.clone(),
                json!({ "Front": template.qfmt, "Back": template.afmt }),
            );
            self.call("updateModelTemplates", Some(json!({
                "model": {
                    "name": model,
                    "templates": Value::Object(templates)
                }
            })))?;
        }
        let styling = self.call("modelStyling", Some(json!({ "modelName": model })))?;
        let css_matches = styling.get("css").and_then(Value::as_str) == Some(template.css.as_str());
        if !css_matches {
            self.call("updateModelStyling", Some(json!({
                "model": { "name": model, "css": template.css }
            })))?;
        }
        let fields = self.model_field_names(model)?;
        if let Ok(mut g) = self.synced.lock() {
            *g = Some(SyncedModel { model: model.to_string(), style: style.clone(), fields: fields.clone() });
        }
        Ok(fields)
    }

    pub fn can_add_notes(&self, notes: &[Note]) -> Result<Vec<bool>> {
        let list: Vec<Value> = notes.iter().map(Note::to_value).collect();
        let result = self.call("canAddNotes", Some(json!({ "notes": list })))?;
        Ok(result.as_array().map(|a| a.iter().map(|v| v.as_bool().unwrap_or(false)).collect()).unwrap_or_default())
    }

    /// Insert a note and return its note id.
    pub fn add_note(&self, note: &Note) -> Result<u64> {
        let result = self.call("addNote", Some(json!({ "note": note.to_value() })))?;
        result.as_u64().ok_or_else(|| Error::Anki("addNote returned no note id".into()))
    }

    /// Upload audio into Anki's media folder; returns `[sound:<name>]`.
    pub fn store_media_file(&self, filename: &str, bytes: &[u8]) -> Result<String> {
        let result = self.call("storeMediaFile", Some(json!({
            "filename": filename,
            "data": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes),
        })))?;
        let name = result.as_str().unwrap_or(filename).to_string();
        Ok(format!("[sound:{name}]"))
    }

    pub fn find_notes(&self, query: &str) -> Result<Vec<u64>> {
        let result = self.call("findNotes", Some(json!({ "query": query })))?;
        Ok(result.as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default())
    }

    pub fn sync(&self) -> Result<()> { self.call("sync", None).map(|_| ()) }

    /// High-level helper: ensure deck/model exist, sync the card style,
    /// optionally attach audio and add the note. Returns the note id.
    #[allow(clippy::too_many_arguments)]
    pub fn add_easydict_note(
        &self,
        deck: &str,
        model: &str,
        fields: BTreeMap<String, String>,
        tags: &str,
        audio: Option<(&str, &[u8])>,
        style: &AnkiStyle,
    ) -> Result<u64> {
        let deck = if deck.trim().is_empty() { NOTE_TYPE_NAME } else { deck.trim() };
        let model = if model.trim().is_empty() { NOTE_TYPE_NAME } else { model.trim() };
        self.ensure_model_with_style(model, style)?;
        if !self.deck_names()?.iter().any(|d| d == deck) {
            self.create_deck(deck)?;
        }
        let tag_list: Vec<String> = tags
            .split([' ', ','])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let mut note = Note::new(deck, model, fields);
        if !tag_list.is_empty() {
            note.tags = tag_list;
        }
        if let Some((filename, bytes)) = audio {
            let sound = self.store_media_file(filename, bytes)?;
            note.fields.insert("Audio".into(), sound);
        }
        match self.add_note(&note) {
            Ok(id) => Ok(id),
            Err(e) => {
                let msg = e.to_string().to_lowercase();
                if msg.contains("model") || msg.contains("模型") {
                    self.invalidate_synced_model();
                }
                Err(e)
            }
        }
    }
}

fn strings(value: Value) -> Result<Vec<String>> {
    value
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .ok_or_else(|| Error::Anki("expected an array of strings".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_json_matches_ankiconnect_shape() {
        let mut fields = BTreeMap::new();
        fields.insert("Word".into(), "hello".into());
        let note = Note::new("EasyDict", NOTE_TYPE_NAME, fields);
        let value = note.to_value();
        assert_eq!(value["deckName"], "EasyDict");
        assert_eq!(value["fields"]["Word"], "hello");
        assert_eq!(value["options"]["allowDuplicate"], false);
        assert_eq!(value["tags"][0], "easydict");
    }

    #[test]
    fn endpoint_trims_trailing_slash() {
        assert_eq!(Client::new("http://127.0.0.1:8765/", None).endpoint(), DEFAULT_ENDPOINT);
    }
}
