//! Anki note creation over AnkiConnect, the desktop counterpart of
//! `AnkiDroidClient.kt` / `AnkiNote.kt`.
//!
//! AnkiConnect speaks the same JSON shape as Anki's collection layer, so the
//! card fields (Word/Phonetic/RawEntry/Audio/...) are kept identical to the
//! Android app; only the transport differs (HTTP JSON instead of a content
//! provider).

mod note;

pub use note::{EntryGroup, Field, NoteFields, build_multi, detect_lang, highlight_context};

use std::collections::BTreeMap;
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

const CARD_CSS: &str = r#"
.card { font-family: "Segoe UI", "Microsoft YaHei", sans-serif; font-size: 18px; text-align: center; }
.ed-dict, .ed-def-page { text-align: left; }
.ed-query { color: #c00; }
.front-phonetic { color: #666; font-size: 0.9em; }
"#;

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
pub struct Client {
    endpoint: String,
    proxy: Option<String>,
}

impl Client {
    pub fn new(endpoint: impl Into<String>, proxy: Option<&str>) -> Self {
        Self {
            endpoint: endpoint.into().trim_end_matches('/').to_string(),
            proxy: proxy.map(str::to_string),
        }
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

    /// Create the EasyDict note type with the same field names and a minimal
    /// card template, then return the fields in Anki's order.
    pub fn create_model(&self, model: &str) -> Result<Vec<String>> {
        self.call("createModel", Some(json!({
            "modelName": model,
            "inOrderFields": NOTE_FIELDS,
            "css": CARD_CSS,
            "isCloze": false,
            "cardTemplates": [{
                "Name": "EasyDict",
                "Front": "{{#Phonetic}}<div class=\"front-phonetic\">{{Phonetic}}</div>{{/Phonetic}}<main>{{Word}}</main>",
                "Back": "{{FrontSide}}<hr id=answer><div class=\"ed-dict\">{{RawEntry}}</div>{{#Context}}<div>{{Context}}</div>{{/Context}}"
            }]
        })))?;
        self.model_field_names(model)
    }

    /// Returns the model's field order, creating the note type when missing.
    pub fn ensure_model(&self, model: &str) -> Result<Vec<String>> {
        if self.model_names()?.iter().any(|m| m == model) {
            return self.model_field_names(model);
        }
        self.create_model(model)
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

    /// High-level helper: ensure deck/model exist, optionally attach audio and
    /// add the note. Returns the note id.
    pub fn add_easydict_note(
        &self,
        fields: BTreeMap<String, String>,
        tags: &[String],
        audio: Option<(&str, &[u8])>,
    ) -> Result<u64> {
        self.ensure_model(NOTE_TYPE_NAME)?;
        if !self.deck_names()?.iter().any(|d| d == "EasyDict") {
            self.create_deck("EasyDict")?;
        }
        let mut note = Note::new("EasyDict", NOTE_TYPE_NAME, fields);
        if !tags.is_empty() { note.tags = tags.to_vec(); }
        if let Some((filename, bytes)) = audio {
            let sound = self.store_media_file(filename, bytes)?;
            note.fields.insert("Audio".into(), sound);
        }
        self.add_note(&note)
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
