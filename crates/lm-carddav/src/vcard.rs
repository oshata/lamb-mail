use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum VCardVersion {
    #[default]
    V3,
    V4,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VCardProp {
    pub group: Option<String>,
    pub name: String,
    pub params: Vec<(String, Vec<String>)>,
    pub value: String,
}

impl VCardProp {
    pub fn to_vcard_line(&self) -> String {
        let mut out = String::new();
        if let Some(ref g) = self.group {
            out.push_str(g);
            out.push('.');
        }
        out.push_str(&self.name.to_ascii_uppercase());
        for (k, vals) in &self.params {
            out.push(';');
            out.push_str(&k.to_ascii_uppercase());
            if !vals.is_empty() {
                out.push('=');
                out.push_str(&vals.join(","));
            }
        }
        out.push(':');
        out.push_str(&self.value);
        out
    }

    pub fn label(&self) -> Option<String> {
        for (k, vals) in &self.params {
            if k.eq_ignore_ascii_case("TYPE") && !vals.is_empty() {
                return Some(vals.join(","));
            }
        }
        None
    }

    pub fn is_preferred(&self) -> bool {
        self.params.iter().any(|(k, vals)| {
            (k.eq_ignore_ascii_case("PREF") && vals.first().is_none_or(|v| v != "0"))
                || (k.eq_ignore_ascii_case("TYPE")
                    && vals.iter().any(|v| v.eq_ignore_ascii_case("PREF")))
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypedValue {
    pub value: String,
    pub label: Option<String>,
    pub is_preferred: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VCard {
    pub version: VCardVersion,
    pub uid: Option<String>,
    pub display_name: Option<String>,
    pub family_name: Option<String>,
    pub given_name: Option<String>,
    pub organization: Option<String>,
    pub title: Option<String>,
    /// Normalized `YYYY-MM-DD` or `--MM-DD` when parseable.
    pub birthday: Option<String>,
    pub emails: Vec<TypedValue>,
    pub phones: Vec<TypedValue>,
    pub props: Vec<VCardProp>,
}

pub fn unfold_vcard(input: &str) -> Vec<String> {
    let norm = input.replace("\r\n", "\n").replace('\r', "\n");
    let mut out: Vec<String> = Vec::new();
    for raw in norm.split('\n') {
        if let Some(rest) = raw.strip_prefix(' ').or_else(|| raw.strip_prefix('\t')) {
            if let Some(last) = out.last_mut() {
                last.push_str(rest);
                continue;
            }
        }
        out.push(raw.to_string());
    }
    out
}

pub fn fold_vcard_line(line: &str) -> String {
    if line.len() <= 75 {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len() + line.len() / 32);
    let mut bytes = 0usize;
    for ch in line.chars() {
        let len = ch.len_utf8();
        if bytes + len > 75 && bytes > 0 {
            out.push_str("\r\n ");
            bytes = 1;
        }
        out.push(ch);
        bytes += len;
    }
    out
}

fn unescape_vcard(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') | Some('N') => out.push('\n'),
                Some(',') => out.push(','),
                Some(';') => out.push(';'),
                Some(':') => out.push(':'),
                Some('\\') => out.push('\\'),
                Some(o) => {
                    out.push('\\');
                    out.push(o);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn escape_vcard(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.replace("\r\n", "\n").chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            ',' => out.push_str("\\,"),
            ';' => out.push_str("\\;"),
            other => out.push(other),
        }
    }
    out
}

pub fn normalize_birthday(raw: &str) -> Option<String> {
    let s = raw.trim().split('T').next().unwrap_or("").trim();
    if s.is_empty() {
        return None;
    }
    // RFC 6350 omits year with `--MM-DD` or `--MMDD`
    if let Some(rest) = s.strip_prefix("--") {
        let digits: String = rest.chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.len() == 4 {
            return Some(format!("--{}-{}", &digits[0..2], &digits[2..4]));
        }
        return None;
    }
    let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() == 8 {
        return Some(format!(
            "{}-{}-{}",
            &digits[0..4],
            &digits[4..6],
            &digits[6..8]
        ));
    }
    None
}

fn parse_prop_line(line: &str) -> Option<VCardProp> {
    let mut in_quotes = false;
    let mut colon_idx = None;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ':' if !in_quotes => {
                colon_idx = Some(idx);
                break;
            }
            _ => {}
        }
    }
    let colon = colon_idx?;
    let head = &line[..colon];
    let value = &line[colon + 1..];

    let mut head_parts = Vec::new();
    let mut cur = String::new();
    let mut q = false;
    for ch in head.chars() {
        match ch {
            '"' => {
                q = !q;
                cur.push(ch);
            }
            ';' if !q => {
                head_parts.push(cur.clone());
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    head_parts.push(cur);

    let full_name = head_parts.first()?.trim();
    if full_name.is_empty() {
        return None;
    }
    let (group, name) = if let Some((g, n)) = full_name.split_once('.') {
        (Some(g.to_string()), n.to_ascii_uppercase())
    } else {
        (None, full_name.to_ascii_uppercase())
    };

    let mut params = Vec::new();
    for p in head_parts.into_iter().skip(1) {
        let trimmed = p.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let vals = v
                .split(',')
                .map(|x| x.trim().trim_matches('"').to_string())
                .filter(|x| !x.is_empty())
                .collect();
            params.push((k.trim().to_ascii_uppercase(), vals));
        } else {
            // vCard 3.0 bare type param like `EMAIL;INTERNET;WORK:...`
            params.push(("TYPE".to_string(), vec![trimmed.to_string()]));
        }
    }

    Some(VCardProp {
        group,
        name,
        params,
        value: value.to_string(),
    })
}

pub fn parse_vcard(raw: &str) -> Result<VCard, String> {
    let lines = unfold_vcard(raw);
    let mut props = Vec::new();
    let mut inside = false;
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.eq_ignore_ascii_case("BEGIN:VCARD") {
            inside = true;
            continue;
        }
        if trimmed.eq_ignore_ascii_case("END:VCARD") {
            break;
        }
        if !inside {
            continue;
        }
        if let Some(prop) = parse_prop_line(&line) {
            props.push(prop);
        }
    }
    if props.is_empty() {
        return Err("empty or missing VCARD component".into());
    }

    let mut version = VCardVersion::V3;
    let mut uid = None;
    let mut display_name = None;
    let mut family_name = None;
    let mut given_name = None;
    let mut organization = None;
    let mut title = None;
    let mut birthday = None;
    let mut emails = Vec::new();
    let mut phones = Vec::new();

    for prop in &props {
        match prop.name.as_str() {
            "VERSION" => {
                if prop.value.trim().starts_with('4') {
                    version = VCardVersion::V4;
                } else {
                    version = VCardVersion::V3;
                }
            }
            "UID" => {
                let v = prop.value.trim();
                if !v.is_empty() {
                    uid = Some(v.to_string());
                }
            }
            "FN" => {
                let v = unescape_vcard(prop.value.trim());
                if !v.is_empty() {
                    display_name = Some(v);
                }
            }
            "N" => {
                let mut parts = prop.value.split(';');
                let fam = parts
                    .next()
                    .map(|s| unescape_vcard(s.trim()))
                    .unwrap_or_default();
                let giv = parts
                    .next()
                    .map(|s| unescape_vcard(s.trim()))
                    .unwrap_or_default();
                if !fam.is_empty() {
                    family_name = Some(fam);
                }
                if !giv.is_empty() {
                    given_name = Some(giv);
                }
            }
            "ORG" => {
                let first = prop
                    .value
                    .split(';')
                    .next()
                    .map(|s| unescape_vcard(s.trim()))
                    .unwrap_or_default();
                if !first.is_empty() {
                    organization = Some(first);
                }
            }
            "TITLE" => {
                let v = unescape_vcard(prop.value.trim());
                if !v.is_empty() {
                    title = Some(v);
                }
            }
            "BDAY" => {
                if let Some(norm) = normalize_birthday(&prop.value) {
                    birthday = Some(norm);
                }
            }
            "EMAIL" => {
                let v = prop
                    .value
                    .trim()
                    .strip_prefix("mailto:")
                    .unwrap_or(prop.value.trim());
                if !v.is_empty() {
                    emails.push(TypedValue {
                        value: v.to_string(),
                        label: prop.label(),
                        is_preferred: prop.is_preferred(),
                    });
                }
            }
            "TEL" => {
                let v = prop
                    .value
                    .trim()
                    .strip_prefix("tel:")
                    .unwrap_or(prop.value.trim());
                if !v.is_empty() {
                    phones.push(TypedValue {
                        value: v.to_string(),
                        label: prop.label(),
                        is_preferred: prop.is_preferred(),
                    });
                }
            }
            _ => {}
        }
    }

    Ok(VCard {
        version,
        uid,
        display_name,
        family_name,
        given_name,
        organization,
        title,
        birthday,
        emails,
        phones,
        props,
    })
}

impl VCard {
    /// Lossless serializer preserving unknown `X-*` properties and targeting `version` (default 3.0 per 05 §8.1).
    pub fn to_vcard_string(&self, version: VCardVersion) -> String {
        let mut lines = vec![
            "BEGIN:VCARD".to_string(),
            match version {
                VCardVersion::V3 => "VERSION:3.0".to_string(),
                VCardVersion::V4 => "VERSION:4.0".to_string(),
            },
        ];
        for p in &self.props {
            if p.name.eq_ignore_ascii_case("VERSION") {
                continue;
            }
            lines.push(p.to_vcard_line());
        }
        lines.push("END:VCARD".to_string());

        let mut out = String::new();
        for l in lines {
            out.push_str(&fold_vcard_line(&l));
            out.push_str("\r\n");
        }
        out
    }
}

/// Build a vCard from contact fields (preserving existing unknown `X-*` properties if given).
#[allow(clippy::too_many_arguments)]
pub fn build_vcard_from_fields(
    uid: &str,
    display_name: &str,
    given_name: Option<&str>,
    family_name: Option<&str>,
    organization: Option<&str>,
    title: Option<&str>,
    birthday: Option<&str>,
    emails: &[String],
    phones: &[String],
    existing_raw: Option<&str>,
    target_version: VCardVersion,
) -> VCard {
    let mut extra_props = Vec::new();
    if let Some(raw) = existing_raw {
        if let Ok(prev) = parse_vcard(raw) {
            for p in prev.props {
                if !matches!(
                    p.name.as_str(),
                    "VERSION" | "UID" | "FN" | "N" | "ORG" | "TITLE" | "BDAY" | "EMAIL" | "TEL"
                ) {
                    extra_props.push(p);
                }
            }
        }
    }

    let mut props = Vec::new();
    props.push(VCardProp {
        group: None,
        name: "UID".into(),
        params: Vec::new(),
        value: uid.to_string(),
    });
    props.push(VCardProp {
        group: None,
        name: "FN".into(),
        params: Vec::new(),
        value: escape_vcard(display_name),
    });
    let fam = family_name.unwrap_or("");
    let giv = given_name.unwrap_or("");
    if !fam.is_empty() || !giv.is_empty() {
        props.push(VCardProp {
            group: None,
            name: "N".into(),
            params: Vec::new(),
            value: format!("{};{};;;", escape_vcard(fam), escape_vcard(giv)),
        });
    }
    if let Some(org) = organization.filter(|s| !s.trim().is_empty()) {
        props.push(VCardProp {
            group: None,
            name: "ORG".into(),
            params: Vec::new(),
            value: escape_vcard(org.trim()),
        });
    }
    if let Some(t) = title.filter(|s| !s.trim().is_empty()) {
        props.push(VCardProp {
            group: None,
            name: "TITLE".into(),
            params: Vec::new(),
            value: escape_vcard(t.trim()),
        });
    }
    let norm_bday = birthday.and_then(normalize_birthday);
    if let Some(ref bday) = norm_bday {
        props.push(VCardProp {
            group: None,
            name: "BDAY".into(),
            params: Vec::new(),
            value: bday.clone(),
        });
    }
    let mut email_entries = Vec::new();
    for (idx, addr) in emails.iter().enumerate() {
        let trimmed = addr.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut params = Vec::new();
        if idx == 0 {
            params.push(("PREF".into(), vec!["1".into()]));
        }
        props.push(VCardProp {
            group: None,
            name: "EMAIL".into(),
            params,
            value: trimmed.to_string(),
        });
        email_entries.push(TypedValue {
            value: trimmed.to_string(),
            label: None,
            is_preferred: idx == 0,
        });
    }
    let mut phone_entries = Vec::new();
    for (idx, tel) in phones.iter().enumerate() {
        let trimmed = tel.trim();
        if trimmed.is_empty() {
            continue;
        }
        props.push(VCardProp {
            group: None,
            name: "TEL".into(),
            params: Vec::new(),
            value: trimmed.to_string(),
        });
        phone_entries.push(TypedValue {
            value: trimmed.to_string(),
            label: None,
            is_preferred: idx == 0,
        });
    }
    props.extend(extra_props);

    VCard {
        version: target_version,
        uid: Some(uid.to_string()),
        display_name: Some(display_name.to_string()),
        family_name: family_name.map(|s| s.to_string()),
        given_name: given_name.map(|s| s.to_string()),
        organization: organization.map(|s| s.to_string()),
        title: title.map(|s| s.to_string()),
        birthday: norm_bday,
        emails: email_entries,
        phones: phone_entries,
        props,
    }
}
