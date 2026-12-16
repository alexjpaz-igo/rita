//! rita's one masking scheme, in Rust. The Python twin is `sdk/python/rita_mask`; both read the same
//! table (`sdk/python/rita_mask/table.json`, compiled in here) and must turn the vectors in
//! `proto/mask/vectors.json` into the same text. The contract is in `proto/README.md` ("Masking").
//!
//! A token is `<KIND:hhhhhhhh>`: the first 8 hex characters of HMAC-SHA256(key, `KIND:` +
//! lower(trim(value))). [`Masker::scoped`] derives the key for one scope, such as a session.

use regex::{Regex, RegexBuilder};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::sync::OnceLock;

const TABLE: &str = include_str!("../../../sdk/python/rita_mask/table.json");

/// One row of the table.
pub struct Pattern {
    pub kind: String,
    /// `secret`, `pii`, or `leak` (audited, never masked).
    pub class: String,
    re: Regex,
    group: usize,
    check: String,
    switch: String,
    /// `core`, `strict` or empty.
    leak: String,
    mask: bool,
}

pub struct Table {
    pub patterns: Vec<Pattern>,
    name_cues: Vec<String>,
    common_words: HashSet<String>,
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|s| s.as_str().map(str::to_string)).collect()
}

/// The table, parsed and compiled once. A table that does not load is a build defect, caught by the
/// tests: every pattern must compile here as well as in Python.
pub fn table() -> &'static Table {
    static T: OnceLock<Table> = OnceLock::new();
    T.get_or_init(|| {
        let doc: Value = serde_json::from_str(TABLE).expect("the mask table is JSON");
        let text = |p: &Value, k: &str| p[k].as_str().unwrap_or_default().to_string();
        let patterns = doc["patterns"]
            .as_array()
            .expect("the mask table has patterns")
            .iter()
            .map(|p| {
                let flags = text(p, "flags");
                let re = RegexBuilder::new(p["re"].as_str().unwrap_or_default())
                    .case_insensitive(flags.contains('i'))
                    .dot_matches_new_line(flags.contains('s'))
                    .build()
                    .unwrap_or_else(|e| panic!("mask table pattern {} does not compile: {e}", text(p, "kind")));
                Pattern {
                    kind: text(p, "kind"),
                    class: text(p, "class"),
                    re,
                    group: p["group"].as_u64().unwrap_or(0) as usize,
                    check: text(p, "check"),
                    switch: text(p, "switch"),
                    leak: text(p, "leak"),
                    mask: p["mask"].as_bool().unwrap_or(true),
                }
            })
            .collect();
        Table {
            patterns,
            name_cues: strings(&doc["name_cues"]),
            common_words: strings(&doc["common_words"]).into_iter().collect(),
        }
    })
}

/// HMAC-SHA256 (RFC 2104).
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(msg);
    let mut outer = Sha256::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn luhn(value: &str) -> bool {
    let ds: Vec<u32> = value.chars().filter_map(|c| c.to_digit(10).filter(|_| c.is_ascii_digit())).collect();
    if ds.len() < 13 {
        return false;
    }
    let sum: u32 = ds.iter().rev().enumerate().map(|(i, d)| if i % 2 == 1 { (d * 2) % 10 + (d * 2) / 10 } else { *d }).sum();
    sum.is_multiple_of(10)
}

fn public_ip(value: &str) -> bool {
    let parts: Vec<u32> = value
        .split('.')
        .map(|p| if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) { p.parse().unwrap_or(256) } else { 256 })
        .collect();
    if parts.len() != 4 || parts.iter().any(|p| *p > 255) {
        return false;
    }
    let (a, b) = (parts[0], parts[1]);
    !([10, 127, 100].contains(&a) || (a == 192 && b == 168) || (a == 172 && (16..=31).contains(&b)))
}

/// The named checks the table uses where a pattern would need lookaround. `start..end` is the whole
/// match; `value` is the part that becomes the token. The same checks are in `rita_mask.check`.
pub fn check(name: &str, text: &str, start: usize, end: usize, value: &str) -> bool {
    let before = text[..start].chars().next_back();
    let mut rest = text[end..].chars();
    let (after, next) = (rest.next(), rest.next());
    let is = |c: Option<char>, f: &dyn Fn(char) -> bool| c.is_some_and(f);
    match name {
        "" => true,
        "luhn" => luhn(value),
        "card" => {
            let digits: Vec<char> = value.chars().filter(char::is_ascii_digit).collect();
            luhn(value) && !(digits.len() == 13 && digits[0] == '1')
        }
        "not-service-email" => {
            let lower = value.to_lowercase();
            let (local, domain) = lower.split_once('@').unwrap_or((&lower, ""));
            let service = ["noreply", "no-reply", "donotreply", "do-not-reply", "git"].contains(&local)
                || domain == "users.noreply.github.com";
            !service
        }
        "not-sha1" => value.chars().count() != 40,
        "has-digit" => value.chars().any(|c| c.is_ascii_digit()),
        "not-placeholder" => !value.starts_with("secret://") && !value.chars().all(|c| "x*.".contains(c)),
        "standalone" => !is(before, &|c| word(c) || c == '-') && !is(after, &|c| word(c) || c == '-'),
        "public-ip" => public_ip(value),
        "hostname" => {
            !is(before, &|c| word(c) || "/.-".contains(c)) && !(after == Some('.') && is(next, &|c| c.is_ascii_alphabetic()))
        }
        "long-secret" => {
            !is(before, &|c| c.is_ascii_alphanumeric() || "+/=_-".contains(c))
                && value.chars().any(|c| c.is_ascii_digit())
                && value.chars().any(|c| c.is_ascii_alphabetic())
                && !value.chars().all(|c| "0123456789abcdef".contains(c))
        }
        "person" => !is(before, &|c| word(c) || "@/.-".contains(c)) && !is(after, &|c| word(c) || "@-".contains(c)),
        other => panic!("unknown check {other:?} in the mask table"),
    }
}

fn overlaps(taken: &[(usize, usize)], s: usize, e: usize) -> bool {
    taken.iter().any(|&(a, b)| s < b && a < e)
}

/// Every accepted match of one pattern, leftmost first: `(start, end)` of the group. A match the
/// check refuses, or that overlaps a span already taken, is retried one character on.
fn matches(re: &Regex, text: &str, group: usize, check_name: &str, taken: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos <= text.len() {
        let Some(caps) = re.captures_at(text, pos) else { break };
        let whole = caps.get(0).expect("group 0");
        let next = whole.start() + text[whole.start()..].chars().next().map_or(1, char::len_utf8);
        let accepted = caps.get(group).filter(|g| {
            g.end() > g.start()
                && check(check_name, text, whole.start(), whole.end(), g.as_str())
                && !overlaps(taken, g.start(), g.end())
        });
        match accepted {
            Some(g) => {
                out.push((g.start(), g.end()));
                pos = if whole.end() > whole.start() { whole.end() } else { next };
            }
            None => pos = next,
        }
    }
    out
}

fn token_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"<[A-Z][A-Z0-9_]*:[0-9a-f]{8}>").expect("compiles"))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub kind: String,
    /// `secret` or `pii`.
    pub class: String,
    pub token: String,
    /// The value the token stands for, as tokenised: kept in memory only, never in a reply.
    pub value: String,
    pub start: usize,
    pub end: usize,
}

pub struct Masker {
    key: Vec<u8>,
    config: Map<String, Value>,
    allow: HashSet<String>,
    allow_emails: Vec<String>,
    cue: Regex,
    people: Option<Regex>,
}

fn defaults() -> Map<String, Value> {
    let v = json!({"secrets": true, "emails": true, "phones": true, "street_addresses": true, "ips": "private_only_keep",
                   "person_names": "allowlist", "allow_names": [], "allow_emails": [], "name_cues": [], "people": []});
    v.as_object().cloned().unwrap_or_default()
}

impl Masker {
    /// A masker under `key`, with the settings in `config` (the keys of `rita_mask.DEFAULT_CONFIG`;
    /// others are ignored) and extra known `people`.
    pub fn new(key: &[u8], config: &Value, people: &[String]) -> Masker {
        let mut cfg = defaults();
        for (k, v) in config.as_object().into_iter().flatten() {
            cfg.insert(k.clone(), v.clone());
        }
        let allow: HashSet<String> = strings(&cfg["allow_names"]).iter().map(|n| n.to_lowercase()).collect();
        let allow_emails: Vec<String> =
            strings(&cfg["allow_emails"]).iter().map(|e| e.trim().to_lowercase()).filter(|e| !e.is_empty()).collect();
        let mut cues = table().name_cues.clone();
        cues.extend(strings(&cfg["name_cues"]));
        let alt: Vec<String> = cues.iter().map(|c| regex::escape(c)).collect();
        let cue = Regex::new(&format!(r"\b(?:{})\s+([A-Z][a-z]{{2,}})(\s[A-Z][a-z]{{2,}})?\b", alt.join("|"))).expect("cue regex");
        let mut names = strings(&cfg["people"]);
        names.extend(people.iter().cloned());
        let people = Masker::people_re(&names, &allow);
        Masker { key: key.to_vec(), config: cfg, allow, allow_emails, cue, people }
    }

    /// The same masker under a key derived for one scope: HMAC-SHA256(key, `scope:` + scope).
    pub fn scoped(&self, scope: &str) -> Masker {
        let key = hmac_sha256(&self.key, format!("scope:{scope}").as_bytes());
        Masker { key: key.to_vec(), config: self.config.clone(), allow: self.allow.clone(), allow_emails: self.allow_emails.clone(), cue: self.cue.clone(), people: self.people.clone() }
    }

    fn people_re(names: &[String], allow: &HashSet<String>) -> Option<Regex> {
        let common = &table().common_words;
        let mut parts: HashSet<String> = HashSet::new();
        for n in names.iter().filter(|n| !n.trim().is_empty() && !n.starts_with('#')) {
            let n = n.trim();
            parts.insert(n.to_string());
            for w in n.split_whitespace() {
                let lower = w.to_lowercase();
                if w.chars().count() >= 3 && !common.contains(&lower) && !allow.contains(&lower) {
                    parts.insert(w.to_string());
                }
            }
        }
        if parts.is_empty() {
            return None;
        }
        let mut parts: Vec<String> = parts.into_iter().collect();
        parts.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()).then_with(|| a.cmp(b)));
        let alt: Vec<String> = parts.iter().map(|p| regex::escape(p)).collect();
        Regex::new(&format!("(?:{})(?:'s)?", alt.join("|"))).ok()
    }

    /// An address `allow_emails` lists: the exact address, or any address at a listed `@domain`.
    fn email_allowed(&self, value: &str) -> bool {
        let v = value.trim().to_lowercase();
        self.allow_emails.iter().any(|a| if a.starts_with('@') { v.ends_with(a.as_str()) } else { *a == v })
    }

    fn on(&self, switch: &str) -> bool {
        switch.is_empty()
            || !matches!(self.config.get(switch), Some(Value::Bool(false) | Value::Null) | None)
                && !matches!(self.config.get(switch).and_then(Value::as_str), Some("off" | "keep"))
    }

    pub fn token(&self, kind: &str, value: &str) -> String {
        let digest = hmac_sha256(&self.key, format!("{kind}:{}", value.to_lowercase().trim()).as_bytes());
        let hex: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
        format!("<{kind}:{hex}>")
    }

    /// Every secret and piece of personal data in a text, leftmost first, without overlaps.
    pub fn scan(&self, text: &str) -> Vec<Finding> {
        let mut taken: Vec<(usize, usize)> = token_re().find_iter(text).map(|m| (m.start(), m.end())).collect();
        let mut found: Vec<Finding> = Vec::new();
        let mut take = |kind: &str, class: &str, s: usize, e: usize, value: &str, taken: &mut Vec<(usize, usize)>| {
            taken.push((s, e));
            found.push(Finding { kind: kind.into(), class: class.into(), token: self.token(kind, value), value: value.into(), start: s, end: e });
        };
        for p in table().patterns.iter().filter(|p| p.mask && self.on(&p.switch)) {
            for (s, e) in matches(&p.re, text, p.group, &p.check, &taken) {
                if p.kind == "EMAIL" && self.email_allowed(&text[s..e]) {
                    taken.push((s, e)); // kept as written, and no other pattern reads inside it
                    continue;
                }
                take(&p.kind, &p.class, s, e, &text[s..e], &mut taken);
            }
        }
        if self.on("person_names") {
            for caps in self.cue.captures_iter(text) {
                let first = caps.get(1).expect("group 1");
                let (s, e) = (first.start(), caps.get(2).unwrap_or(first).end());
                if !self.allow.contains(&first.as_str().to_lowercase()) && !overlaps(&taken, s, e) {
                    take("PERSON", "pii", s, e, &text[s..e], &mut taken);
                }
            }
            if let Some(people) = &self.people {
                for (s, e) in matches(people, text, 0, "person", &taken) {
                    let value = text[s..e].strip_suffix("'s").unwrap_or(&text[s..e]);
                    take("PERSON", "pii", s, e, value, &mut taken);
                }
            }
        }
        found.sort_by_key(|f| f.start);
        found
    }

    /// The text with every finding replaced by its token.
    pub fn mask(&self, text: &str) -> (String, Vec<Finding>) {
        let found = self.scan(text);
        (replace(text, &found), found)
    }
}

/// The text with each finding (from [`Masker::scan`] of this text) replaced by its token.
pub fn replace(text: &str, found: &[Finding]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for f in found {
        out.push_str(&text[at..f.start]);
        out.push_str(&f.token);
        at = f.end;
    }
    out.push_str(&text[at..]);
    out
}

/// The kinds of secret and personal data still readable in a text, lower case and sorted. `strict`
/// adds what may not leave a device although masking keeps it (any IP, host names, home paths,
/// long key-like runs). The same audit as `rita_mask.leaks`.
pub fn leaks(text: &str, strict: bool) -> Vec<String> {
    let mut kinds: Vec<String> = table()
        .patterns
        .iter()
        .filter(|p| p.leak == "core" || (strict && p.leak == "strict"))
        .filter(|p| !matches(&p.re, text, p.group, &p.check, &[]).is_empty())
        .map(|p| p.kind.to_lowercase())
        .collect();
    kinds.sort();
    kinds.dedup();
    kinds
}

#[cfg(test)]
mod tests {
    use super::*;

    const VECTORS: &str = include_str!("../../../proto/mask/vectors.json");

    /// proto/mask/vectors.json, the file `sdk/python/tests/test_mask.py` also runs: the same text out
    /// of both engines, so the built-in and the Python library cannot drift.
    #[test]
    fn every_shared_vector() {
        let doc: Value = serde_json::from_str(VECTORS).unwrap();
        let expand = |text: &str| {
            let mut text = text.to_string();
            for (name, parts) in doc["parts"].as_object().unwrap() {
                text = text.replace(&format!("{{{name}}}"), &strings(parts).concat());
            }
            text
        };
        let vectors = doc["vectors"].as_array().unwrap();
        assert!(vectors.len() >= 20);
        for v in vectors {
            let name = v["name"].as_str().unwrap();
            let mut m = Masker::new(v["key"].as_str().unwrap_or("rita").as_bytes(), &v["config"], &strings(&v["people"]));
            if let Some(scope) = v["scope"].as_str() {
                m = m.scoped(scope);
            }
            let text = expand(v["text"].as_str().unwrap());
            let (masked, found) = m.mask(&text);
            assert_eq!(masked, expand(v["masked"].as_str().unwrap()), "{name}");
            assert_eq!(found.iter().map(|f| f.kind.as_str()).collect::<Vec<_>>(), strings(&v["kinds"]), "{name}");
            assert_eq!(leaks(&text, false), strings(&v["leaks"]), "{name}");
            assert_eq!(leaks(&text, true), strings(&v["strict_leaks"]), "{name}");
        }
    }

    #[test]
    fn hmac_matches_rfc_4231_and_the_fixed_vector() {
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        // RFC 4231, test case 2.
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // A key longer than the block is hashed first (RFC 4231, test case 6).
        let long = [0xaau8; 131];
        assert_eq!(
            hex(&hmac_sha256(&long, b"Test Using Larger Than Block-Size Key - Hash Key First")),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
        assert_eq!(Masker::new(b"rita", &Value::Null, &[]).token("EMAIL", " User@Example.com "), "<EMAIL:7f0f7592>");
    }

    #[test]
    fn every_check_in_the_table_is_known_and_every_pattern_compiles() {
        for p in &table().patterns {
            check(&p.check, "1.2.3.4", 0, 7, "1.2.3.4");
            assert!(["secret", "pii", "leak"].contains(&p.class.as_str()), "{}", p.kind);
        }
        assert!(table().patterns.len() >= 25);
    }

    #[test]
    #[should_panic(expected = "unknown check")]
    fn an_unknown_check_is_refused() {
        check("lookbehind", "x", 0, 1, "x");
    }
}
