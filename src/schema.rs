//! A small validator for the JSON Schema keywords that the files in `schema/`
//! use. An unsupported keyword is a panic, which the tests would show.
use crate::{
    error::{fail, need},
    json::{is_hash, is_hex},
};
use anyhow::Result;
use serde_json::Value;
use std::{collections::HashMap, sync::LazyLock};

const FILES: [(&str, &str); 3] = [
    ("log.schema.json", include_str!("../schema/log.schema.json")),
    ("objects.schema.json", include_str!("../schema/objects.schema.json")),
    ("versions.schema.json", include_str!("../schema/versions.schema.json")),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Schema {
    Log,
    Object,
    Versions,
}

struct Compiled {
    nodes: Vec<Node>,
    log: usize,
    versions: usize,
    /// Definitions in the object schema, by kind.
    kinds: HashMap<&'static str, usize>,
}

static COMPILED: LazyLock<Compiled> = LazyLock::new(|| {
    let documents =
        FILES.iter().map(|(name, text)| (*name, serde_json::from_str(text).expect("valid schema file"))).collect();
    let mut c = Compiler { documents, nodes: vec![], known: HashMap::new() };
    let log = c.reference(FILES[0].0, "#");
    let versions = c.reference(FILES[2].0, "#");
    let kinds = ["checkpoint", "project", "track", "clip", "lane", "cue"]
        .map(|k| (k, c.reference(FILES[1].0, &format!("#/$defs/{k}"))))
        .into();
    Compiled { nodes: c.nodes, log, versions, kinds }
});

#[derive(Default)]
struct Node {
    never: bool,
    types: Vec<&'static str>,
    required: Vec<String>,
    properties: HashMap<String, usize>,
    additional: Option<usize>,
    names: Option<usize>,
    prefix: Vec<usize>,
    items: Option<usize>,
    min_items: Option<usize>,
    max_items: Option<usize>,
    unique: bool,
    one_of: Vec<usize>,
    any_of: Vec<usize>,
    not: Option<usize>,
    when: Option<usize>,
    then: Option<usize>,
    otherwise: Option<usize>,
    to: Option<usize>,
    constant: Option<Value>,
    options: Vec<Value>,
    pattern: Option<fn(&str) -> bool>,
    length: Option<(usize, usize)>,
    minimum: Option<f64>,
    maximum: Option<f64>,
    above: Option<f64>,
}

struct Compiler {
    documents: HashMap<&'static str, Value>,
    nodes: Vec<Node>,
    known: HashMap<String, usize>,
}

impl Compiler {
    fn reference(&mut self, file: &'static str, target: &str) -> usize {
        let (name, pointer) = target.split_once('#').unwrap_or((target, ""));
        let file = FILES.iter().map(|f| f.0).find(|f| *f == name).unwrap_or(file);
        let key = format!("{file}#{pointer}");
        if let Some(&id) = self.known.get(&key) {
            return id;
        }
        // Reserve the slot first, so a schema may refer to itself.
        let id = self.nodes.len();
        self.nodes.push(Node::default());
        self.known.insert(key, id);
        let value = self.documents[file].pointer(pointer).expect("schema reference").clone();
        self.nodes[id] = self.node(file, &value);
        id
    }
    fn child(&mut self, file: &'static str, value: &Value) -> usize {
        let node = self.node(file, value);
        self.nodes.push(node);
        self.nodes.len() - 1
    }
    fn children(&mut self, file: &'static str, value: &Value) -> Vec<usize> {
        value.as_array().unwrap().iter().map(|v| self.child(file, v)).collect()
    }
    fn node(&mut self, file: &'static str, value: &Value) -> Node {
        let mut n = Node::default();
        let Some(map) = value.as_object() else {
            n.never = value == &Value::Bool(false);
            return n;
        };
        for (word, v) in map {
            let count = v.as_u64().map(|v| v as usize);
            match word.as_str() {
                "$schema" | "$defs" | "title" | "description" => {}
                "$ref" => n.to = Some(self.reference(file, v.as_str().unwrap())),
                "type" => {
                    let names = v.as_array().cloned().unwrap_or_else(|| vec![v.clone()]);
                    n.types = names.iter().map(|t| kind(t.as_str().unwrap())).collect();
                }
                "required" => n.required = v.as_array().unwrap().iter().map(|s| s.as_str().unwrap().into()).collect(),
                "properties" => {
                    for (k, v) in v.as_object().unwrap() {
                        let id = self.child(file, v);
                        n.properties.insert(k.clone(), id);
                    }
                }
                "additionalProperties" => n.additional = Some(self.child(file, v)),
                "propertyNames" => n.names = Some(self.child(file, v)),
                "prefixItems" => n.prefix = self.children(file, v),
                "items" => n.items = Some(self.child(file, v)),
                "minItems" => n.min_items = count,
                "maxItems" => n.max_items = count,
                "uniqueItems" => n.unique = v == &Value::Bool(true),
                "oneOf" => n.one_of = self.children(file, v),
                "anyOf" => n.any_of = self.children(file, v),
                "not" => n.not = Some(self.child(file, v)),
                "if" => n.when = Some(self.child(file, v)),
                "then" => n.then = Some(self.child(file, v)),
                "else" => n.otherwise = Some(self.child(file, v)),
                "const" => n.constant = Some(v.clone()),
                "enum" => n.options = v.as_array().unwrap().clone(),
                "pattern" => n.pattern = Some(pattern(v.as_str().unwrap())),
                "minLength" => n.length.get_or_insert((0, usize::MAX)).0 = count.unwrap(),
                "maxLength" => n.length.get_or_insert((0, usize::MAX)).1 = count.unwrap(),
                "minimum" => n.minimum = v.as_f64(),
                "maximum" => n.maximum = v.as_f64(),
                "exclusiveMinimum" => n.above = v.as_f64(),
                word => panic!("unsupported schema keyword {word}"),
            }
        }
        n
    }
}

fn kind(name: &str) -> &'static str {
    ["object", "array", "string", "number", "integer", "boolean", "null"]
        .into_iter()
        .find(|k| *k == name)
        .expect("schema type")
}

/// The patterns in the schemas, as code. This avoids a regular expression engine.
fn pattern(text: &str) -> fn(&str) -> bool {
    if text == "/" {
        return |s| s.contains('/');
    }
    match text.get(..8) {
        Some("^[0-9a-f") if text.ends_with("{64}$") => is_hash,
        Some("^[0-9a-f") if text.ends_with("{16}$") => |s| is_hex(s, 16),
        Some("^\\d{4}-(") => is_time,
        Some("^(?!\\s)[") => is_plain_name,
        _ => panic!("unsupported schema pattern {text}"),
    }
}

/// RFC 3339 in UTC, ending in Z, with up to nine fractional digits.
pub fn is_time(text: &str) -> bool {
    let b = text.as_bytes();
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    let value = |i: usize| (b[i] - b'0') * 10 + b[i + 1] - b'0';
    b.len() >= 20
        && b[b.len() - 1] == b'Z'
        && [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')].iter().all(|&(i, c)| b[i] == c)
        && [0..4, 5..7, 8..10, 11..13, 14..16, 17..19].into_iter().all(digits)
        && (1..=12).contains(&value(5))
        && (1..=31).contains(&value(8))
        && value(11) < 24
        && value(14) < 60
        && value(17) <= 60
        && match b.len() {
            20 => true,
            n => (22..=30).contains(&n) && b[19] == b'.' && digits(20..n - 1),
        }
}

fn is_plain_name(text: &str) -> bool {
    !text.is_empty() && text.trim() == text && !text.chars().any(|c| c == '/' || c == '~' || c.is_control())
}

fn is_type(value: &Value, kind: &str) -> bool {
    match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        // JSON Schema counts 1.0 as an integer. Section 4 does not.
        "integer" => value.is_u64() || value.is_i64(),
        "boolean" => value.is_boolean(),
        _ => value.is_null(),
    }
}

type Check = Result<(), (String, String)>;

fn check(nodes: &[Node], id: usize, value: &Value) -> Check {
    let n = &nodes[id];
    let no = |text: String| Err((String::new(), text));
    let within = |part: &str, result: Check| {
        result.map_err(|(path, text)| (if path.is_empty() { part.to_owned() } else { format!("{part}/{path}") }, text))
    };
    if n.never {
        return no("is not allowed here".into());
    }
    if let Some(to) = n.to {
        check(nodes, to, value)?
    }
    if !n.types.is_empty() && !n.types.iter().any(|t| is_type(value, t)) {
        return no(format!("must be {}", n.types.join(" or ")));
    }
    if n.constant.as_ref().is_some_and(|c| c != value) {
        return no(format!("must be {}", n.constant.as_ref().unwrap()));
    }
    if !n.options.is_empty() && !n.options.contains(value) {
        return no(format!("must be one of {}", Value::Array(n.options.clone())));
    }
    match value {
        Value::String(s) => {
            if n.pattern.is_some_and(|p| !p(s)) {
                return no(format!("has an invalid format: {s:?}"));
            }
            if let Some((low, high)) = n.length
                && !(low..=high).contains(&s.chars().count())
            {
                return no(format!("must have {low} to {high} characters"));
            }
        }
        Value::Number(v) => {
            let v = v.as_f64().unwrap_or(f64::NAN);
            if n.minimum.is_some_and(|m| v < m) || n.maximum.is_some_and(|m| v > m) || n.above.is_some_and(|m| v <= m) {
                return no(format!("is out of range: {v}"));
            }
        }
        Value::Array(items) => {
            if n.min_items.is_some_and(|m| items.len() < m) || n.max_items.is_some_and(|m| items.len() > m) {
                return no(format!("has the wrong number of items: {}", items.len()));
            }
            for (i, item) in items.iter().enumerate() {
                if let Some(&id) = n.prefix.get(i).or(n.items.as_ref()) {
                    // Building the path only on failure keeps valid input fast.
                    if let Err(e) = check(nodes, id, item) {
                        return within(&i.to_string(), Err(e));
                    }
                }
            }
            if n.unique {
                let mut seen = std::collections::HashSet::new();
                if !items.iter().all(|v| seen.insert(v.to_string())) {
                    return no("repeats an item".into());
                }
            }
        }
        Value::Object(map) => {
            for name in &n.required {
                if !map.contains_key(name) {
                    return no(format!("needs the member {name:?}"));
                }
            }
            if !n.properties.is_empty() || n.additional.is_some() || n.names.is_some() {
                for (name, v) in map {
                    if let Some(id) = n.names {
                        within(name, check(nodes, id, &Value::String(name.clone())))?
                    }
                    if let Some(&id) = n.properties.get(name).or(n.additional.as_ref()) {
                        within(name, check(nodes, id, v))?
                    }
                }
            }
        }
        _ => {}
    }
    if !n.one_of.is_empty() || !n.any_of.is_empty() {
        let all = if n.one_of.is_empty() { &n.any_of } else { &n.one_of };
        let mut deepest = None;
        let mut passed = 0;
        for &id in all {
            match check(nodes, id, value) {
                Ok(()) => {
                    passed += 1;
                    // The kinds in `oneOf` exclude each other by a constant.
                    break;
                }
                Err(e) if deepest.as_ref().is_none_or(|(p, _): &(String, _)| e.0 != "kind" && e.0.len() >= p.len()) => {
                    deepest = Some(e)
                }
                Err(_) => {}
            }
        }
        if passed == 0 {
            return Err(deepest.unwrap_or_default());
        }
    }
    if n.not.is_some_and(|id| check(nodes, id, value).is_ok()) {
        return no(format!("must not be {value}"));
    }
    if let Some(id) = n.when {
        let next = if check(nodes, id, value).is_ok() { n.then } else { n.otherwise };
        if let Some(id) = next {
            check(nodes, id, value)?
        }
    }
    Ok(())
}

/// Check a document's shape. `place` names it in the error.
pub fn validate(schema: Schema, value: &Value, place: &str) -> Result<()> {
    let Compiled { nodes, log, versions, kinds } = &*COMPILED;
    let root = match schema {
        Schema::Log => *log,
        Schema::Versions => *versions,
        // Going straight to one definition is faster than trying each in turn.
        Schema::Object => {
            let kind = value.get("kind").map_or("checkpoint", |k| k.as_str().unwrap_or("?"));
            match kinds.get(kind) {
                Some(id) => *id,
                None => fail!(Invalid, "{place}: unknown kind {kind:?}"),
            }
        }
    };
    if let Err((path, text)) = check(nodes, root, value) {
        let path = if path.is_empty() { "document" } else { &path };
        let text: String = text.chars().take(200).collect();
        fail!(Invalid, "{place}: {path} {text}")
    }
    Ok(())
}

/// Check the name of a version, tag or working copy, as in section 7.
pub fn name(text: &str) -> Result<()> {
    need!(
        text.len() <= 128 && text != "HEAD" && is_plain_name(text),
        Usage,
        "Invalid name {text:?}. Use 1 to 128 bytes without / or ~, and not HEAD."
    );
    Ok(())
}
