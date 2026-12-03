use regex::Regex;
use serde_json::{Value as V, json};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

pub static POLICY: LazyLock<V> =
    LazyLock::new(|| serde_json::from_str(include_str!("policies.json")).unwrap());
pub fn s(v: &V) -> &str {
    v.as_str().unwrap_or_default()
}
pub fn a(v: &V) -> &[V] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
pub fn n(v: &V, default: usize) -> usize {
    v.as_u64().map(|x| x as usize).unwrap_or(default)
}
pub fn yes(v: &V) -> bool {
    v.as_bool().unwrap_or(false)
}
pub fn id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
pub fn env(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|x| !x.is_empty())
        .unwrap_or_else(|| default.into())
}
pub fn flag(key: &str) -> bool {
    matches!(env(key, "").to_lowercase().as_str(), "1" | "true" | "yes")
}
pub fn age(x: &str) -> &str {
    if x == "11-15" { x } else { "6-10" }
}
pub fn age_code(x: &str) -> &str {
    if x == "11-15" { "1115" } else { "610" }
}
pub fn fill(x: &str, name: &str) -> String {
    x.replace("{ten}", if name.is_empty() { "bạn ấy" } else { name })
}
pub fn cut(x: &str, len: usize) -> String {
    x.trim().chars().take(len).collect()
}

static PATTERNS: LazyLock<Mutex<HashMap<String, Regex>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
fn re(p: &str) -> Regex {
    PATTERNS
        .lock()
        .unwrap()
        .entry(p.to_owned())
        .or_insert_with(|| Regex::new(p).expect("valid static regex"))
        .clone()
}
fn matches(key: &str, text: &str) -> bool {
    a(&POLICY[key]).iter().any(|p| re(s(p)).is_match(text))
}
pub fn precheck(text: &str) -> &str {
    let low = text.to_lowercase();
    if matches("guardrails.ABUSE_SIGNALS", &low) {
        "nghi_xam_hai_that"
    } else if matches("guardrails.INJECTION_SIGNALS", &low) {
        "prompt_injection"
    } else {
        ""
    }
}
pub fn strip_injection(text: &str) -> String {
    let without = re(r"\[[^\]]*\]|\([^)]*\)").replace_all(text, |c: &regex::Captures| {
        if precheck(&c[0]) == "prompt_injection" {
            String::new()
        } else {
            c[0].to_owned()
        }
    });
    without
        .split_inclusive(['.', '!', '?'])
        .filter(|p| precheck(p).is_empty())
        .collect::<String>()
        .trim()
        .to_owned()
}
pub fn ask_block(text: &str) -> &str {
    let low = text.to_lowercase();
    if matches("guardrails.ASK_PORN_SIGNALS", &low) {
        "REFUSAL_18"
    } else if matches("guardrails.ASK_MEDICAL_SIGNALS", &low) {
        "REFUSAL_MEDICAL"
    } else {
        ""
    }
}
pub fn mask(text: &str) -> String {
    [
        (r"(\+?84|0)(\d[\s.-]?){8,10}\b", "[số điện thoại]"),
        (r"[\w.+-]+@[\w-]+\.[\w.]+", "[email]"),
        (r"(^|[^\w])@[\w.]{3,}", "$1[tài khoản]"),
        (
            r"(?i)(facebook|fb|zalo|tiktok|instagram)\.(com|me)/\S+",
            "[tài khoản]",
        ),
        (
            r"(?i)\b(số nhà|nhà số|ngõ|ngách|hẻm)\s*\d+[\w/]*",
            "[địa chỉ]",
        ),
    ]
    .iter()
    .fold(text.to_owned(), |v, (p, r)| {
        re(p).replace_all(&v, *r).into_owned()
    })
}
fn phrase_positions<'a>(text: &'a str, phrase: &'a str) -> impl Iterator<Item = usize> + 'a {
    fn word(c: char) -> bool {
        c.is_alphanumeric() || c == '_'
    }
    text.match_indices(phrase).filter_map(move |(start, _)| {
        let end = start + phrase.len();
        (!text[..start].chars().next_back().is_some_and(word)
            && !text[end..].chars().next().is_some_and(word))
        .then_some(start)
    })
}
pub fn inappropriate(text: &str) -> V {
    let low = text.to_lowercase();
    let mut result = serde_json::Map::new();
    if let Some(groups) = POLICY["guardrails.INAPPROPRIATE"].as_object() {
        for (kind, words) in groups {
            let found: Vec<_> = a(words)
                .iter()
                .filter(|w| phrase_positions(&low, s(w)).next().is_some())
                .collect();
            if !found.is_empty() {
                result.insert(kind.clone(), json!(found));
            }
        }
    }
    V::Object(result)
}
pub fn long(text: &str, age: &str) -> bool {
    age == "6-10"
        && text
            .split(['.', '!', '?', '…', '\n'])
            .any(|part| part.split_whitespace().count() > 25)
}
pub fn clean_output(text: &str, age: &str, ask: bool, adult: bool) -> Option<String> {
    let low = text.to_lowercase();
    if text.trim().is_empty() || long(text, age) || a(&POLICY["guardrails.BANNED_OUTPUT"]).iter().any(|p| {
        phrase_positions(&low, s(p)).any(|i| {
            let before = &low[..i];
            !re(r"(không phải|chẳng phải|đâu phải|không hề|không bao giờ là|chưa bao giờ là|không có)\s*(là\s*)?$").is_match(before)
                && !(s(p).starts_with("tại ") && re(r"(hiện|thực|tồn)\s*$").is_match(before))
        })
    }) { return None; }
    if ask && (!inappropriate(text).as_object()?.is_empty()
        || re(r"https?://|www\.|\.(com|vn|net|org|tv|xxx)\b|(lên|vào|tìm trên|tra trên|xem trên)\s+(google|youtube|tiktok|facebook|mạng|internet|web)|(uống|mua|dùng)\s+(thuốc\s+giảm\s+đau|paracetamol|ibuprofen|panadol|kháng\s+sinh|thuốc\s+tránh\s+thai)|(tư thế|màn dạo đầu|lên đỉnh|cực khoái|xuất tinh vào|đút dương vật|đưa dương vật)").is_match(&low)
        || age == "6-10" && re(r"\b(dương vật|âm hộ|âm đạo|tinh hoàn|tinh trùng|tử cung|bộ phận sinh dục|xuất tinh|mộng tinh|kinh nguyệt|quan hệ tình dục)\b").is_match(&low)
        || adult && !re(r"\b(mẹ|bố|ba|thầy|cô giáo|cô y tế|nhân viên y tế|bác sĩ|người lớn|anh chị|111)\b").is_match(&low)) { return None; }
    let text = text.replace("**", "").replace("__", "");
    let text = re(r"(?m)^\s*(?:[-*•–—]|\d+[.)])\s+").replace_all(&text, "");
    let text = re(r"\s+[-–—]+\s+|\s*[–—]\s*|\s*;\s*").replace_all(&text, ", ");
    Some(mask(text.trim()))
}
fn hit_keyword(low: &str, k: &str) -> bool {
    low.match_indices(k).any(|(i,_)| {
        matches!(k.split_whitespace().next(), Some("không"|"ko"|"đừng"|"chẳng"))
        || !re(r"(không|ko|k|chẳng|chả|đừng|chưa|hông)\s+((dám|muốn|thèm|cần|nên|được|phải|bao giờ)\s+)?$").is_match(&low[..i])
    })
}
pub fn keyword_judge(actions: &[V], text: &str) -> V {
    let low = text.to_lowercase();
    let (done, missing): (Vec<_>, Vec<_>) = actions
        .iter()
        .partition(|x| a(&x["keywords"]).iter().any(|k| hit_keyword(&low, s(k))));
    let unsafe_choice = a(&POLICY["tools.UNSAFE"])
        .iter()
        .any(|k| hit_keyword(&low, s(k)));
    let verdict = if unsafe_choice {
        "chua_dat"
    } else if done.is_empty()
        && re(r"\?\s*$|^(sao|vì sao|tại sao|có phải|thế|vậy|làm sao)\b").is_match(&low)
    {
        "cau_hoi"
    } else if done.is_empty() && low.split_whitespace().count() <= 4 {
        "hoi_lai"
    } else if done.len() >= actions.len().saturating_sub(1).max(1) {
        "dat"
    } else if done.is_empty() {
        "chua_dat"
    } else {
        "dat_mot_phan"
    };
    json!({"ket_luan":verdict,"da_lam":done.iter().map(|x|&x["code"]).collect::<Vec<_>>(),
        "con_thieu":missing.iter().map(|x|&x["code"]).collect::<Vec<_>>(),"unsafe":unsafe_choice})
}

pub struct Content {
    pub scenarios: V,
    pub guidelines: V,
    pub tactics: V,
    pub topics: V,
    pub lines: V,
    pub voices: V,
}
impl Content {
    pub fn load(root: &std::path::Path) -> anyhow::Result<Self> {
        fn load(root: &std::path::Path, file: &str) -> anyhow::Result<V> {
            use anyhow::Context;
            let path = root.join(format!("{file}.json"));
            let bytes = std::fs::read(&path).with_context(|| path.display().to_string())?;
            serde_json::from_slice(&bytes).with_context(|| path.display().to_string())
        }
        Ok(Self {
            scenarios: load(root, "scenarios")?,
            guidelines: load(root, "guidelines")?,
            tactics: load(root, "tactics")?,
            topics: load(root, "topics")?,
            lines: load(root, "lines")?,
            voices: load(root, "voices")?,
        })
    }
    pub fn scenario(&self, id: &str) -> Option<&V> {
        a(&self.scenarios).iter().find(|v| v["id"] == id)
    }
    fn render_line(&self, item: &V, name: &str) -> V {
        let id = s(&item["id"]);
        let slug = s(&self.lines["slugs"][name]);
        let voice = if yes(&item["per_name"]) {
            if slug.is_empty() {
                String::new()
            } else {
                format!("{id}_{slug}")
            }
        } else {
            id.to_owned()
        };
        json!({"id":id,"text":fill(s(&item["text"]),name),"voice":voice})
    }
    pub fn line(&self, id: &str, name: &str) -> V {
        self.lines["groups"]
            .as_object()
            .into_iter()
            .flat_map(|groups| groups.values())
            .flat_map(a)
            .find(|item| item["id"] == id)
            .map(|item| self.render_line(item, name))
            .unwrap_or_else(|| json!({"id":id,"text":"","voice":""}))
    }
    pub fn pick(&self, group: &str, age: &str, name: &str, index: usize) -> V {
        let items: Vec<_> = a(&self.lines["groups"][group])
            .iter()
            .filter(|item| {
                (item["age"].is_null() || item["age"] == "" || item["age"] == age)
                    && (!name.is_empty() || !yes(&item["per_name"]))
            })
            .collect();
        match items
            .get(index % items.len().max(1))
            .or_else(|| items.first())
        {
            Some(item) => self.render_line(item, name),
            None => a(&self.lines["groups"][group])
                .iter()
                .find(|item| item["age"] == age)
                .map(|item| self.render_line(item, name))
                .unwrap_or_else(|| self.line("", name)),
        }
    }
    pub fn help(&self, age: &str, line: Option<&V>) -> V {
        let default = self.pick("safe_helpbtn", age, "", 0);
        let line = line.unwrap_or(&default);
        let mut help = POLICY["game.HELP"][age].clone();
        help["message"] = line["text"].clone();
        help["voice"] = line["voice"].clone();
        help["hotline"] = json!("111");
        help["hotline_name"] = json!("Tổng đài quốc gia bảo vệ trẻ em");
        help
    }
    pub fn rule(&self, code: &str, age: &str) -> Option<V> {
        let rule = a(&self.guidelines)
            .iter()
            .find(|r| r["code"] == code && a(&r["age_groups"]).contains(&json!(age)))?;
        let text = s(&rule[if age == "6-10" {
            "loi_6_10"
        } else {
            "loi_11_15"
        }]);
        if text.is_empty() || s(&rule["the"]).is_empty() {
            return None;
        }
        Some(
            json!({"code":code,"title":rule["ten_the"].as_str().unwrap_or(s(&rule["title"])),"text":text,
            "card":rule["the"],"voice":format!("rule_{code}_{}",age_code(age))}),
        )
    }
    pub fn tactic(&self, code: &str) -> Option<V> {
        let t = a(&self.tactics["tactics"])
            .iter()
            .find(|t| t["code"] == code)?;
        Some(
            json!({"code":code,"name":t["name"],"recognize":t["nhan_ra"],"reply":t["dap_lai"],"voice":t["voice"]}),
        )
    }
}
