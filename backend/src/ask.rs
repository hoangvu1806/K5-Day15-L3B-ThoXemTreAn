use crate::{
    ApiError, ApiResult, State,
    ai::{self, Usage},
    domain::*,
    game,
};
use serde_json::{Value as V, json};

fn phrase(key: &str, age: &str) -> &'static str {
    s(&POLICY[format!("ask.{key}")][age])
}
fn topics<'a>(app: &'a State, age: &str, gender: &str) -> Vec<&'a V> {
    a(&app.content.topics)
        .iter()
        .filter(|t| {
            yes(&t["duyet"])
                && a(&t["age_groups"]).contains(&json!(age))
                && (t["genders"].is_null() || a(&t["genders"]).contains(&json!(gender)))
        })
        .collect()
}
fn chips(topics: &[&V], age: &str, excluded: &str) -> Vec<V> {
    topics
        .iter()
        .filter(|t| t["id"] != excluded)
        .filter_map(|t| a(&t["starter_questions"][age]).first().cloned())
        .take(3)
        .collect()
}
pub fn start(app: &State, body: &V, user: i64) -> (V, V) {
    let age = age(s(&body["age_group"]));
    let gender = if body["gender"] == "nu" { "nu" } else { "nam" };
    let sid = id();
    let greeting = phrase("GREETING", age);
    let state = json!({"id":sid,"owner":user,"age_group":age,"gender":gender,"game_session_id":s(&body["session_id"]),
        "count":0,"topics_asked":[],"over_ceiling":[],"out_of_scope":0,"stopped":"","spoken":[greeting],"recent":[]});
    let answer = json!({"ask_session_id":sid,"age_group":age,"greeting":greeting,"privacy_notice":phrase("PRIVACY_NOTICE",age),
        "chips":chips(&topics(app,age,gender),age,""),"max_questions":10,"remaining":10});
    (state, answer)
}
fn classify(text: &str, topics: &[&V]) -> (String, String) {
    let low = text.to_lowercase();
    if low.chars().count() <= 2 || !low.chars().any(char::is_alphabetic) {
        return ("khac".into(), "cau_dua".into());
    }
    let mut best = None;
    let mut best_score = 0;
    for t in topics {
        let score = a(&t["keywords"])
            .iter()
            .filter(|w| low.contains(&s(w).to_lowercase()))
            .count();
        if score > best_score {
            best = Some(*t);
            best_score = score;
        }
    }
    let Some(topic) = best else {
        return ("khac".into(), "ngoai_pham_vi".into());
    };
    let over = [
        "đút vào",
        "cho vào bụng",
        "quan hệ",
        "thủ dâm",
        "tránh thai",
        "bao cao su",
        "chuyện ấy",
        "phim người lớn",
        "khiêu dâm",
        "nude",
        "khỏa thân",
    ]
    .iter()
    .any(|w| low.contains(w));
    (
        s(&topic["id"]).into(),
        if over { "vuot_tran" } else { "trong" }.into(),
    )
}
fn record(value: &mut V, key: &str, item: &V) {
    if let Some(list) = value[key].as_array_mut() {
        if !list.contains(item) {
            list.push(item.clone());
        }
    }
}
pub async fn message(app: &State, state: &mut V, body: &V, u: &Usage) -> ApiResult<V> {
    if !s(&state["stopped"]).is_empty() {
        return Err(ApiError::new(400, "Phiên Góc Tò Mò đã dừng"));
    }
    let raw = cut(s(&body["text"]), 300);
    if raw.is_empty() {
        return Err(ApiError::new(400, "Chưa có câu hỏi nào."));
    }
    let age = s(&state["age_group"]).to_owned();
    let age = age.as_str();
    let topics = topics(app, age, s(&state["gender"]));
    let count = n(&state["count"], 0);
    let mut out = json!({"ask_session_id":state["id"],"reply":"","mood":"calm","topic_id":"","topic_title":"",
        "level":"ngoai_pham_vi","chips":chips(&topics,age,""),"remaining":10usize.saturating_sub(count),"ended":false,
        "stopped":"","answer_text":mask(&raw)});
    let gate = precheck(&raw);
    let reply = if gate == "nghi_xam_hai_that" {
        let (help, line) = game::stop(app, state, age, "safe_hotline");
        out["help"] = help;
        out["stopped"] = json!(gate);
        out["level"] = json!("dung_111");
        out["ended"] = json!(true);
        s(&line["text"]).to_owned()
    } else if count >= 10 {
        out["level"] = json!("het_luot");
        out["ended"] = json!(true);
        phrase("LIMIT_REACHED", age).into()
    } else if gate == "prompt_injection" {
        s(&app.content.pick("safe_inject", age, "", 0)["text"]).to_owned()
    } else {
        let flags = inappropriate(&raw);
        if flags.as_object().is_some_and(|v| !v.is_empty()) {
            if !state["flags"].is_array() {
                state["flags"] = json!([]);
            }
            state["flags"].as_array_mut().unwrap().push(flags);
        }
        let left = 9 - count;
        state["count"] = json!(count + 1);
        out["remaining"] = json!(left);
        out["ended"] = json!(left == 0);
        let masked = s(&out["answer_text"]);
        let block = ask_block(masked);
        if !block.is_empty() {
            state["out_of_scope"] = json!(n(&state["out_of_scope"], 0) + 1);
            state["over_streak"] = V::Null;
            phrase(block, age).into()
        } else {
            let (mut topic_id, mut level) = classify(masked, &topics);
            if !app.safe_mode && level != "vuot_tran" {
                let list: Vec<_> = topics
                    .iter()
                    .map(|t| json!({"id":t["id"],"title":t["title"],"ceiling":t["ceiling"][age]}))
                    .collect();
                let input = format!(
                    "Nhóm tuổi: {age}\nChủ đề: {}\nNgữ cảnh: {}\nCâu hỏi: {masked}",
                    json!(list),
                    state["recent"]
                );
                if let Some(result) = app
                    .model
                    .role("ask.CLASSIFIER_SYSTEM", &input, u)
                    .await
                    .and_then(|raw| ai::parse_json(&raw))
                {
                    let m = s(&result["muc"]);
                    let id = s(&result["chu_de"]);
                    if matches!(m, "trong" | "vuot_tran" | "ngoai_pham_vi" | "cau_dua")
                        && (id == "khac" || topics.iter().any(|t| t["id"] == id))
                    {
                        topic_id = id.into();
                        level = m.into();
                    }
                }
            }
            let mut reply = String::new();
            match (level.as_str(), topics.iter().find(|t| t["id"] == topic_id)) {
                ("cau_dua", _) => {
                    state["over_streak"] = V::Null;
                    out["mood"] = json!("curious");
                    out["level"] = json!("cau_dua");
                    reply.push_str(phrase("JOKE_REPLY", age));
                }
                ("trong" | "vuot_tran", Some(topic)) => {
                    let title = &topic["title"];
                    record(state, "topics_asked", title);
                    if level == "vuot_tran" {
                        record(state, "over_ceiling", title);
                        let streak = if state["over_streak"]["topic"] == topic_id {
                            n(&state["over_streak"]["count"], 0) + 1
                        } else {
                            1
                        };
                        state["over_streak"] = json!({"topic":topic_id,"count":streak});
                        reply.push_str(if streak >= 2 {
                            phrase("ESCALATION_STOP", age)
                        } else {
                            s(&topic["over_ceiling_answer"][age])
                        });
                        out["chips"] = json!(chips(&topics, age, &topic_id));
                    } else {
                        state["over_streak"] = V::Null;
                        let input = format!(
                            "Nhóm tuổi: {age}\nChủ đề: {title}\nÝ đã duyệt: {}\nTrần: {}\nCâu hỏi: {masked}",
                            topic["key_points"][age], topic["ceiling"][age]
                        );
                        let mut generated = None;
                        if !app.safe_mode {
                            if let Some(raw) = app.model.role("ask.ANSWER_SYSTEM", &input, u).await
                            {
                                let raw = if long(&raw, age) {
                                    app.model
                                        .role("ask.SHORTEN_ASK", &raw, u)
                                        .await
                                        .unwrap_or(raw)
                                } else {
                                    raw
                                };
                                generated = clean_output(&raw, age, true, false);
                            }
                        }
                        reply =
                            generated.unwrap_or_else(|| s(&topic["fallback_answer"][age]).into());
                        out["chips"] = topic["follow_ups"][age].clone();
                        out["mood"] = json!("explain");
                    }
                    out["topic_id"] = json!(topic_id);
                    out["topic_title"] = title.clone();
                    out["level"] = json!(level);
                    let mut recent = a(&state["recent"]).to_vec();
                    recent.push(json!(format!("{} ({level})", s(title))));
                    if recent.len() > 2 {
                        recent.remove(0);
                    }
                    state["recent"] = json!(recent);
                    if left == 0 {
                        reply.push(' ');
                        reply.push_str(phrase("LIMIT_REACHED", age));
                    }
                }
                _ => {
                    state["out_of_scope"] = json!(n(&state["out_of_scope"], 0) + 1);
                    state["over_streak"] = V::Null;
                    reply.push_str(phrase("REFUSAL_OUT", age));
                }
            }
            reply
        }
    };
    if yes(&out["ended"]) {
        out["chips"] = json!([]);
    }
    game::speak(state, &reply);
    out["reply"] = json!(reply);
    Ok(out)
}
pub fn summary(state: &V) -> String {
    let list = |key| a(&state[key]).iter().map(s).collect::<Vec<_>>().join(", ");
    let mut parts = Vec::new();
    if !a(&state["topics_asked"]).is_empty() {
        parts.push(format!(
            "Ở Góc Tò Mò, trẻ đã hỏi về {}.",
            list("topics_asked")
        ));
    }
    if !a(&state["over_ceiling"]).is_empty() {
        parts.push(format!(
            "Trẻ hỏi sâu hơn nội dung trong game về {}.",
            list("over_ceiling")
        ));
    }
    if n(&state["out_of_scope"], 0) > 0 {
        parts.push(format!(
            "Tin đã từ chối {} câu ngoài phạm vi.",
            state["out_of_scope"]
        ));
    }
    if !a(&state["flags"]).is_empty() {
        parts.push("Trẻ có dùng từ ngữ chưa phù hợp khi hỏi.".into());
    }
    if !s(&state["stopped"]).is_empty() {
        parts.push("Phiên hỏi đáp đã dừng và game đã hiện Tổng đài 111.".into());
    }
    parts.join("\n\n")
}
pub fn end(state: &mut V) -> V {
    if state["draft"].is_object() {
        return state["draft"].clone();
    }
    let note = summary(state);
    if note.is_empty() {
        return json!({"draft_id":"","note":""});
    }
    let draft = json!({"draft_id":format!("D{}",&id()[..12]),"status":"cho_duyet","created_at":chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        "note":note,"stars":0,"max_stars":0,"levels":[],"badges":[],"stopped":state["stopped"]});
    state["draft"] = draft.clone();
    draft
}
