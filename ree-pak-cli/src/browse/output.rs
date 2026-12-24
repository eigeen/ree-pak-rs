use ree_pak_browser::contents::{Contents, Reference};
use serde_json::{Map, Value, json};

/// The languages of messages by their numbers in the engine.
pub const LANGUAGES: [&str; 33] = [
    "ja", "en", "fr", "it", "de", "es", "ru", "pl", "nl", "pt", "pt-BR", "ko", "zh-Hant", "zh-Hans", "fi", "sv", "da", "no", "cs",
    "hu", "sk", "ar", "tr", "bg", "el", "ro", "th", "uk", "vi", "id", "fiction", "hi", "es-419",
];

pub fn language_name(language: u32) -> String {
    LANGUAGES.get(language as usize).map_or_else(|| language.to_string(), |name| (*name).to_owned())
}

/// Everything but objects, which are written as they are read. Messages come in `languages`, or in all without any.
pub fn contents_json(contents: &Contents, languages: &[u32]) -> Value {
    match contents {
        Contents::Messages(file) => {
            let messages = file.messages.iter().map(|message| {
                let texts: Map<String, Value> = file
                    .languages
                    .iter()
                    .zip(&message.texts)
                    .filter(|(language, _)| languages.is_empty() || languages.contains(language))
                    .map(|(&language, text)| (language_name(language), json!(text)))
                    .collect();
                json!({"guid": ree_rsz::Guid(message.id).to_string(), "name": message.name, "texts": texts})
            });
            json!({"kind": "messages", "messages": messages.collect::<Vec<_>>()})
        }
        Contents::Materials(materials) => {
            let materials = materials.iter().map(|material| {
                let textures: Vec<Value> = material
                    .textures
                    .iter()
                    .map(|(slot, file)| json!({"slot": slot, "path": file.path, "inGame": file.node.is_some()}))
                    .collect();
                let parameters: Vec<Value> =
                    material.parameters.iter().map(|parameter| json!({"name": parameter.name, "values": numbers(&parameter.values)})).collect();
                json!({"name": material.name, "shader": material.shader.path, "textures": textures, "parameters": parameters})
            });
            json!({"kind": "materials", "materials": materials.collect::<Vec<_>>()})
        }
        Contents::Motions(motions) => {
            let motions = motions.iter().map(|motion| json!({"name": motion.name, "seconds": motion.seconds()}));
            json!({"kind": "motions", "motions": motions.collect::<Vec<_>>()})
        }
        Contents::Objects(_, files) => {
            json!({"kind": "references", "note": "the object types of this game are not available", "files": references(files)})
        }
        Contents::References(files) => json!({"kind": "references", "files": references(files)}),
    }
}

fn references(files: &[Reference]) -> Vec<Value> {
    files.iter().map(|file| json!({"path": file.path, "inGame": file.node.is_some()})).collect()
}

/// As short as they read back the same, where a wider type would show digits they do not have.
fn numbers(values: &[f32]) -> Vec<Value> {
    values.iter().map(|value| value.to_string().parse::<f64>().map_or(Value::Null, |value| json!(value))).collect()
}

/// Indented JSON, with what is short on one line.
pub fn pretty(value: &Value) -> String {
    let mut out = String::new();
    write_pretty(value, 0, &mut out);
    out
}

fn write_pretty(value: &Value, depth: usize, out: &mut String) {
    const SHORT: usize = 100;
    let is_leaf = |value: &Value| !value.is_array() && !value.is_object();
    let is_short = match value {
        Value::Array(items) => items.iter().all(is_leaf),
        Value::Object(fields) => fields.values().all(|value| is_leaf(value) || value.as_array().is_some_and(|items| items.iter().all(is_leaf))),
        _ => true,
    };
    if is_short {
        let line = value.to_string();
        if is_leaf(value) || line.len() <= SHORT {
            out.push_str(&line);
            return;
        }
    }
    let (open, close) = if value.is_array() { ('[', ']') } else { ('{', '}') };
    let line = |depth: usize, out: &mut String| {
        out.push('\n');
        out.extend(std::iter::repeat_n("  ", depth));
    };
    out.push(open);
    let mut first = true;
    let mut item = |key: Option<&String>, value: &Value, out: &mut String| {
        if !std::mem::take(&mut first) {
            out.push(',');
        }
        line(depth + 1, out);
        if let Some(key) = key {
            out.push_str(&json!(key).to_string());
            out.push_str(": ");
        }
        write_pretty(value, depth + 1, out);
    };
    match value {
        Value::Array(items) => items.iter().for_each(|value| item(None, value, out)),
        Value::Object(fields) => fields.iter().for_each(|(key, value)| item(Some(key), value, out)),
        _ => {}
    }
    line(depth, out);
    out.push(close);
}

pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}
