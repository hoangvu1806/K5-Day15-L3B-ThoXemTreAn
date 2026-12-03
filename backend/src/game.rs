use crate::{
    ApiError, ApiResult, State,
    ai::{self, Usage},
    domain::*,
};
use serde_json::{Value as V, json};
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

pub fn speak(state: &mut V, text: &str) {
    if text.trim().is_empty() {
        return;
    }
    if let Some(spoken) = state["spoken"].as_array_mut() {
        if !spoken.iter().any(|v| v == text.trim()) {
            spoken.push(json!(text.trim()));
        }
    }
}
fn progress(g: &V) -> V {
    json!({"index":a(&g["results"]).len(),"total":g["total"],"stars":a(&g["results"]).iter().map(|r|n(&r["stars"],0)).sum::<usize>()})
}
fn visible<'a>(app: &'a State, g: &V) -> Vec<&'a V> {
    a(&app.content.scenarios)
        .iter()
        .filter(|v| {
            v["age_group"] == g["age_group"]
                && (v["genders"].is_null() || a(&v["genders"]).contains(&g["gender"]))
                && (yes(&v["duyet"]) || app.show_drafts)
        })
        .collect()
}
fn available(g: &V, items: &[&V], scene: &V) -> bool {
    let played: HashMap<_, _> = a(&g["results"])
        .iter()
        .map(|r| (s(&r["scenario_id"]), r["result"] == "dat"))
        .collect();
    let tiers: BTreeSet<_> = items.iter().map(|v| n(&v["tier"], 1)).collect();
    let best = tiers
        .iter()
        .copied()
        .filter(|tier| {
            let mut at = items.iter().filter(|v| n(&v["tier"], 1) == *tier);
            at.clone()
                .any(|v| played.get(s(&v["id"])) == Some(&true) || yes(&g["cleared"][s(&v["id"])]))
                || at.all(|v| played.contains_key(s(&v["id"])))
        })
        .max()
        .unwrap_or(0);
    let unlocked = tiers
        .iter()
        .find(|&&t| t > best)
        .or_else(|| tiers.last())
        .copied()
        .unwrap_or(1);
    if n(&scene["tier"], 1) > unlocked {
        return false;
    }
    let step = n(&scene["chain_step"], 0);
    if step < 2 {
        return true;
    }
    let previous: Vec<_> = items
        .iter()
        .filter(|v| v["chain"] == scene["chain"] && n(&v["chain_step"], 0) == step - 1)
        .collect();
    previous.is_empty()
        || previous
            .iter()
            .any(|v| played.contains_key(s(&v["id"])) || !g["cleared"][s(&v["id"])].is_null())
}
fn locations(g: &V) -> &'static [V] {
    a(&POLICY["game.LOCATIONS"][s(&g["age_group"])])
}
fn map(app: &State, g: &V) -> V {
    let items = visible(app, g);
    json!(
        locations(g)
            .iter()
            .filter_map(|loc| {
                let scenes: Vec<_> = items
                    .iter()
                    .filter(|v| v["location"] == loc["id"])
                    .map(|v| {
                        json!({
                            "id":v["id"],"title":v["tieu_de"],"tier":n(&v["tier"],1),"type":kind(v),
                            "open":available(g,&items,v),"draft":!yes(&v["duyet"])
                        })
                    })
                    .collect();
                (!scenes.is_empty())
                    .then(|| json!({"id":loc["id"],"label":loc["label"],"scenes":scenes}))
            })
            .collect::<Vec<_>>()
    )
}
fn suggest(app: &State, g: &V) -> String {
    let items = visible(app, g);
    let eligible: Vec<_> = items
        .iter()
        .filter(|v| {
            available(g, &items, v) && !a(&g["results"]).iter().any(|r| r["scenario_id"] == v["id"])
        })
        .collect();
    eligible
        .iter()
        .find(|v| {
            g["cleared"][s(&v["id"])].is_null()
                && a(&g["results"])
                    .iter()
                    .any(|r| r["topic"] == v["topic"] && n(&r["stars"], 3) < 3)
        })
        .or_else(|| {
            eligible
                .iter()
                .find(|v| g["cleared"][s(&v["id"])].is_null())
        })
        .or_else(|| eligible.first())
        .map(|v| s(&v["location"]).to_owned())
        .unwrap_or_default()
}
fn kind(v: &V) -> &str {
    v["type"].as_str().unwrap_or("mot_cau")
}
fn action_label(v: &V) -> &str {
    let action = s(&v["action"]);
    action
        .split_once(':')
        .map(|(_, x)| x.trim())
        .unwrap_or(action)
}
fn cards(c: &Content, v: &V) -> Vec<V> {
    a(&v["rule_ids"])
        .iter()
        .filter_map(|code| c.rule(s(code), s(&v["age_group"])))
        .collect()
}
pub fn start(app: &State, body: &V, user: i64) -> ApiResult<(V, V)> {
    let age = s(&body["age_group"]);
    let gender = s(&body["gender"]);
    if !matches!(age, "6-10" | "11-15") {
        return Err(ApiError::new(400, "age_group phải là 6-10 hoặc 11-15"));
    }
    if !matches!(gender, "nam" | "nu") {
        return Err(ApiError::new(
            400,
            "Chọn Nam hoặc Nữ để game đặt tên nhân vật chính nhé",
        ));
    }
    let name = s(&app.content.lines["names"][age][gender]);
    let mut cleared = serde_json::Map::new();
    for v in a(&body["cleared"]) {
        if let Some(scene) = app.content.scenario(s(&v["id"])) {
            if scene["age_group"] == age {
                cleared.insert(s(&v["id"]).into(), json!(yes(&v["passed"])));
            }
        }
    }
    let sid = id();
    let greeting = app.content.pick(
        if cleared.is_empty() { "hello" } else { "back" },
        age,
        name,
        0,
    );
    let time = if age == "6-10" && body["hour"].is_number() {
        app.content.line(
            match n(&body["hour"], 0) {
                5..=10 => "time_morning",
                11..=17 => "time_afternoon",
                _ => "time_evening",
            },
            name,
        )
    } else {
        V::Null
    };
    let mut g = json!({"id":sid,"owner":user,"age_group":age,"gender":gender,"name":name,"cleared":cleared,"results":[],
        "current":"","redo":"","attempts":0,"hint_used":false,"stopped":"","spoken":[],"streak":0,"badges":[]});
    let total = visible(app, &g).len().min(5);
    if total == 0 {
        return Err(ApiError::new(404, "Kho chưa có màn cho nhóm tuổi này"));
    }
    g["total"] = json!(total);
    speak(&mut g, s(&greeting["text"]));
    speak(&mut g, s(&time["text"]));
    let out = json!({"session_id":sid,"age_group":age,"gender":gender,"name":name,"dialogue_mode":"kich_ban",
        "map":map(app,&g),"suggest":suggest(app,&g),"greeting":greeting,"time_line":time,"progress":progress(&g),
        "show_drafts":app.show_drafts,"help":app.content.help(age,None)});
    Ok((g, out))
}
fn scenario_public(c: &Content, v: &V, g: &mut V) -> V {
    let name = s(&g["name"]);
    let situation = fill(v["tinh_huong"].as_str().unwrap_or(s(&v["situation"])), name);
    let question = fill(s(&v["cau_hoi"]), name);
    let slug = s(&c.lines["slugs"][name]);
    let voice = s(&v["voice"]);
    let npc = s(&v["scene"]["npc"]);
    let special = &POLICY["game.SCENE_CAST"][s(&v["id"])];
    let info = if special.is_null() {
        &POLICY["game.NPC_CAST"][npc]
    } else {
        special
    };
    let mut cast = vec![json!({"name":name,"role":"Nhân vật chính","kind":"hero"})];
    if !info.is_null() {
        cast.push(json!({"name":info[0],"role":fill(s(&info[1]),name),"kind":"npc","npc":npc}));
    }
    cast.push(json!({"name":"Tin","role":"Bạn cú dẫn truyện","kind":"tin"}));
    let cards = cards(c, v);
    let mut public = json!({"id":v["id"],"age_group":v["age_group"],"type":kind(v),"topic":v["topic"],
        "title":v["tieu_de"],"situation":situation,"question":question,"scene":v["scene"],
        "location":v["location"],"tier":n(&v["tier"],1),"voice":if voice.is_empty(){json!({})}else{json!({
            "tell":format!("{voice}_tell_{slug}"),"ask":format!("{voice}_ask_{slug}")})},
        "key_actions":a(&v["key_actions"]).iter().map(|a|json!({"code":a["code"],"label":action_label(a),"icon":s(&POLICY["game.ACTION_ICONS"][s(&a["code"])])})).collect::<Vec<_>>(),
        "rule_cards":cards,"draft":!yes(&v["duyet"]),"chain":s(&v["chain"]),"chain_step":n(&v["chain_step"],0),"cast":cast});
    if kind(v) == "hoi_thoai" {
        public["speaker"] = v["speaker"].clone();
        public["max_turns"] = json!(n(&v["max_turns"], 3));
    }
    speak(g, &situation);
    speak(g, &question);
    for card in cards {
        speak(g, s(&card["text"]));
    }
    public
}
fn active(g: &V) -> ApiResult<()> {
    if !s(&g["stopped"]).is_empty() {
        return Err(ApiError::new(400, "Phiên chơi đã dừng"));
    }
    Ok(())
}
pub async fn level(app: &State, g: &mut V, location: &str, u: &Usage) -> ApiResult<V> {
    active(g)?;
    if a(&g["results"]).len() >= n(&g["total"], 0) {
        return Err(ApiError::new(
            400,
            "Hết lượt chơi của phiên này rồi, nghỉ một chút nhé",
        ));
    }
    let loc = locations(g)
        .iter()
        .find(|v| v["id"] == location)
        .ok_or_else(|| ApiError::new(404, "Không có địa điểm này"))?;
    let items = visible(app, g);
    let candidates: Vec<_> = items
        .iter()
        .copied()
        .filter(|v| {
            v["location"] == location
                && available(g, &items, v)
                && !a(&g["results"]).iter().any(|r| r["scenario_id"] == v["id"])
        })
        .collect();
    let Some(mut chosen) = candidates.iter().copied().min_by_key(|v| {
        (
            !g["cleared"][s(&v["id"])].is_null(),
            n(&v["chain_step"], 0),
            n(&v["tier"], 1),
        )
    }) else {
        if !items.iter().any(|v| v["location"] == location) {
            return Err(ApiError::new(404, "Chỗ này chưa có màn nào"));
        }
        return Ok(
            json!({"locked":true,"message":"Chỗ này chưa có màn mở trong phiên này, mình sang chỗ khác nhé.","suggest":suggest(app,g),"map":map(app,g)}),
        );
    };
    if candidates.len() > 1 {
        let list: Vec<_> = candidates
            .iter()
            .map(|v| json!({"id":v["id"],"title":v["tieu_de"],"topic":v["topic"],"tier":v["tier"]}))
            .collect();
        let summary: Vec<_> = a(&g["results"])
            .iter()
            .map(|v| json!({"topic":v["topic"],"stars":v["stars"]}))
            .collect();
        if let Some(raw) = app
            .model
            .role(
                "game.DIRECTOR_SYSTEM",
                &format!(
                    "Kết quả: {}\nMàn có thể chọn: {}",
                    json!(summary),
                    json!(list)
                ),
                u,
            )
            .await
        {
            if let Some(v) = candidates.iter().find(|v| raw.trim() == s(&v["id"])) {
                chosen = v;
            }
        }
    }
    for (k, v) in [
        ("current", chosen["id"].clone()),
        ("redo", json!("")),
        ("attempts", json!(0)),
        ("hint_used", json!(false)),
        ("dialogue", V::Null),
        ("detective", V::Null),
        ("last_judge", V::Null),
    ] {
        g[k] = v;
    }
    let place = app.content.line(s(&loc["line"]), s(&g["name"]));
    speak(g, s(&place["text"]));
    let scenario = scenario_public(&app.content, chosen, g);
    let mut out = json!({"locked":false,"scenario":scenario,"place":place,"progress":progress(g)});
    if kind(chosen) == "hoi_thoai" {
        let first = a(&chosen["dialogue"])
            .first()
            .ok_or_else(ApiError::internal)?;
        out["dialogue"] = dialogue_turn(g, chosen, first, 1, "");
    }
    Ok(out)
}
fn dialogue_turn(g: &mut V, v: &V, node: &V, turn: usize, branch: &str) -> V {
    let line = fill(
        a(&node["lines"]).first().map(s).unwrap_or(s(&node["line"])),
        s(&g["name"]),
    );
    let mut tactics = a(&g["dialogue"]["tactics"]).to_vec();
    for t in a(&node["tactics"]) {
        if !tactics.contains(t) {
            tactics.push(t.clone());
        }
    }
    g["dialogue"] = json!({"turn":turn,"tactics":tactics});
    speak(g, &line);
    json!({"ended":false,"turn":turn,"max_turns":n(&v["max_turns"],3),"line":line,"speaker":s(&v["speaker"]["label"]),
        "role":v["speaker"]["role"].as_str().unwrap_or("nguoi_la"),"branch":branch})
}
pub fn stop(app: &State, g: &mut V, age: &str, group: &str) -> (V, V) {
    let line = app.content.pick(group, age, s(&g["name"]), 0);
    g["stopped"] = json!("nghi_xam_hai_that");
    g["dialogue"] = V::Null;
    speak(g, s(&line["text"]));
    (app.content.help(age, Some(&line)), line)
}
fn overlay(out: &mut V, extra: V) {
    if let Some(map) = extra.as_object() {
        for (k, v) in map {
            out[k] = v.clone();
        }
    }
}
fn finish(app: &State, g: &mut V, v: &V, verdict: &V, text: &str, comment: &str, prev: &V) -> V {
    let judgment = s(&verdict["ket_luan"]);
    let result = match judgment {
        "dat" => "dat",
        "hoi_lai" | "cau_hoi" | "ngoai_pham_vi" => "hoi_lai",
        _ => "chua_dat",
    };
    let attempts = n(&g["attempts"], 0) + 1;
    let stars = match judgment {
        "dat" if attempts == 1 => 3,
        "dat" | "dat_mot_phan" => 2,
        _ => 1,
    };
    let mut answers = a(&prev["answers"]).to_vec();
    let mut comments = a(&prev["comments"]).to_vec();
    answers.push(json!(text));
    comments.push(json!(comment));
    let cards = cards(&app.content, v);
    let card_line = app.content.pick(
        "card",
        s(&g["age_group"]),
        s(&g["name"]),
        a(&g["results"]).len(),
    );
    speak(g, s(&card_line["text"]));
    let labels = |key: &str| {
        a(&v["key_actions"])
            .iter()
            .filter(|x| a(&verdict[key]).contains(&x["code"]))
            .map(action_label)
            .collect::<Vec<_>>()
    };
    g["results"].as_array_mut().unwrap().push(json!({"scenario_id":v["id"],"title":v["tieu_de"],"topic":v["topic"],
        "stars":stars,"result":result,"verdict":judgment,"attempts":attempts,"answers":answers,"comments":comments,
        "missing_labels":labels("con_thieu"),"done_labels":labels("da_lam"),"matched":verdict["da_lam"]}));
    g["current"] = json!("");
    let can_retry = kind(v) == "mot_cau" && attempts < 3;
    g["redo"] = if can_retry {
        v["id"].clone()
    } else {
        json!("")
    };
    let correct = if result == "dat" {
        String::new()
    } else {
        a(&v["key_actions"])
            .iter()
            .map(action_label)
            .collect::<Vec<_>>()
            .join(", ")
    };
    json!({"level_complete":true,"stars":stars,"rule_cards":cards,"card_line":card_line,"can_retry":can_retry,
        "attempts_left":if can_retry {3-attempts}else{0},"correct_answer":correct,
        "session_done":a(&g["results"]).len()>=n(&g["total"],0),"suggest":suggest(app,g),"map":map(app,g),"progress":progress(g)})
}
pub async fn answer(app: &State, g: &mut V, body: &V, u: Arc<Usage>) -> ApiResult<V> {
    active(g)?;
    let text = cut(s(&body["text"]), 500);
    if text.is_empty() {
        return Err(ApiError::new(400, "Cậu chưa nói gì cả"));
    }
    let scene_id = s(&body["scenario_id"]);
    let mut prev = V::Null;
    if !scene_id.is_empty() && g["current"] == "" && g["redo"] == scene_id {
        prev = g["results"]
            .as_array_mut()
            .unwrap()
            .pop()
            .ok_or_else(ApiError::internal)?;
        g["attempts"] = prev["attempts"].clone();
        g["current"] = json!(scene_id);
        g["redo"] = json!("");
    }
    let v = app
        .content
        .scenario(scene_id)
        .filter(|_| g["current"] == scene_id)
        .ok_or_else(|| ApiError::new(400, "Màn này không phải màn đang chơi"))?;
    let age = s(&g["age_group"]).to_owned();
    let age = age.as_str();
    let name = s(&g["name"]).to_owned();
    let gate = precheck(&text);
    let mut out =
        json!({"scenario_id":scene_id,"stopped":"","level_complete":false,"mode":kind(v)});
    if gate == "nghi_xam_hai_that" {
        let (help, line) = stop(app, g, age, "safe_hotline");
        overlay(
            &mut out,
            json!({"result":"dung","feedback":line["text"],"stopped":gate,"help":help,"voice":{"line":line["voice"],"tts":false}}),
        );
        return Ok(out);
    }
    let masked = mask(&text);
    let flags = inappropriate(&masked);
    if flags.as_object().is_some_and(|x| !x.is_empty()) {
        if !g["flags"].is_array() {
            g["flags"] = json!([]);
        }
        g["flags"]
            .as_array_mut()
            .unwrap()
            .push(json!({"title":v["tieu_de"],"words":flags}));
    }
    if kind(v) == "hoi_thoai" {
        return dialogue_answer(app, g, v, &text, &masked, gate, out, &u).await;
    }
    let cleaned = if gate == "prompt_injection" {
        mask(&strip_injection(&text))
    } else {
        masked.clone()
    };
    let situation = format!(
        "{} {}",
        fill(
            v["tinh_huong"].as_str().unwrap_or(s(&v["situation"])),
            &name
        ),
        fill(s(&v["cau_hoi"]), &name)
    );
    let (verdict, feedback, voice) = if cleaned.is_empty() {
        let line = app.content.pick("safe_inject", age, &name, 0);
        (
            json!({"ket_luan":"hoi_lai","da_lam":[],"con_thieu":a(&v["key_actions"]).iter().map(|a|&a["code"]).collect::<Vec<_>>()}),
            s(&line["text"]).into(),
            json!({"line":line["voice"],"tts":false}),
        )
    } else {
        let verdict = ai::judge(
            &app.model,
            age,
            &situation,
            a(&v["key_actions"]),
            &cleaned,
            &u,
        )
        .await;
        let fallback = if age == "6-10" {
            "Tớ ghi lại ý của cậu rồi nhé."
        } else {
            "Mình ghi lại ý của bạn rồi."
        };
        let feedback = feedback(
            app,
            age,
            &situation,
            &cleaned,
            &verdict,
            Some(v),
            false,
            u.clone(),
        )
        .await
        .unwrap_or_else(|| fallback.into());
        (verdict, feedback, json!({"line":"","tts":true}))
    };
    g["last_judge"] = verdict.clone();
    g["hint_used"] = json!(false);
    let streak = if text.split_whitespace().count() <= 3 {
        n(&g["streak"], 0) + 1
    } else {
        0
    };
    g["streak"] = json!(streak);
    speak(g, &feedback);
    overlay(
        &mut out,
        json!({"result":"ghi_nhan","verdict":"ghi_nhan","feedback":feedback,"answer_text":masked,
        "voice":voice,"matched_actions":[],"missing_actions":[],"tired":streak>=3}),
    );
    if streak >= 3 {
        out["rest_line"] = app.content.pick("bye", age, &name, streak);
        speak(g, s(&out["rest_line"]["text"]));
    }
    overlay(
        &mut out,
        finish(app, g, v, &verdict, &masked, &feedback, &prev),
    );
    Ok(out)
}
pub async fn feedback(
    app: &State,
    age: &str,
    situation: &str,
    text: &str,
    verdict: &V,
    scene: Option<&V>,
    reveal: bool,
    u: Arc<Usage>,
) -> Option<String> {
    if app.model.fake() {
        return None;
    }
    let code = s(&verdict["ket_luan"]);
    let mut rules: Vec<_> = a(&app.content.guidelines)
        .iter()
        .filter(|r| a(&r["age_groups"]).contains(&json!(age)))
        .collect();
    let low = format!("{situation} {text}").to_lowercase();
    rules.sort_by_key(|r| {
        std::cmp::Reverse((
            scene.is_some_and(|v| a(&v["rule_ids"]).contains(&r["code"])),
            a(&r["keywords"])
                .iter()
                .filter(|kw| low.contains(s(kw)))
                .count(),
        ))
    });
    let rules = json!(rules.into_iter().take(3).collect::<Vec<_>>());
    let extra = if reveal {
        ""
    } else {
        s(&POLICY["agent.HIDE_VERDICT"])
    };
    let input = format!(
        "Nhóm tuổi: {age}\nTình huống: {situation}\nLời của trẻ: {text}\nKết luận: {}\n{}\n{extra}",
        POLICY["agent.VERDICT_TEXT"][code], verdict
    );
    let raw = ai::narrate(app.model.clone(), u.clone(), rules, &input)
        .await
        .ok()?;
    let raw = if long(&raw, age) {
        app.model
            .role("agent.SHORTEN", &raw, &u)
            .await
            .unwrap_or(raw)
    } else {
        raw
    };
    let clean = clean_output(&raw, age, false, false)?;
    if inappropriate(&clean)
        .as_object()
        .is_some_and(|x| !x.is_empty())
        || (!reveal && clean.contains('?'))
    {
        None
    } else {
        Some(clean)
    }
}
async fn dialogue_answer(
    app: &State,
    g: &mut V,
    v: &V,
    text: &str,
    masked: &str,
    gate: &str,
    mut out: V,
    u: &Usage,
) -> ApiResult<V> {
    let age = s(&g["age_group"]).to_owned();
    let turn = n(&g["dialogue"]["turn"], 0);
    if turn == 0 {
        return Err(ApiError::new(400, "Màn hội thoại chưa bắt đầu"));
    }
    let leave = !gate.is_empty()
        || [
            "dừng",
            "dung",
            "stop",
            "thôi",
            "không chơi nữa",
            "ko chơi nữa",
        ]
        .iter()
        .any(|p| text.to_lowercase().starts_with(p));
    let fallback = keyword_judge(a(&v["key_actions"]), masked);
    let mut branch = if leave {
        "thoat_vai"
    } else if yes(&fallback["unsafe"]) {
        "dong_y"
    } else if !a(&fallback["da_lam"]).is_empty() {
        "tu_choi"
    } else {
        "luong_lu"
    };
    if !leave {
        if let Some(label) = app
            .model
            .role(
                "game.BRANCH_SYSTEM",
                &format!("Màn {}. Trẻ trả lời: {masked}", v["tieu_de"]),
                u,
            )
            .await
        {
            if let Some(value) = ["tu_choi", "dong_y", "luong_lu"]
                .into_iter()
                .find(|k| label.trim() == *k)
            {
                branch = value;
            }
        }
    }
    if branch == "luong_lu" && turn < n(&v["max_turns"], 3) {
        if let Some(next) = a(&v["dialogue"])
            .iter()
            .find(|node| n(&node["turn"], 0) == turn + 1)
            .map(|x| &x["next"]["luong_lu"])
            .filter(|x| x.is_object())
        {
            overlay(
                &mut out,
                json!({"result":"tiep","verdict":branch,"feedback":"","answer_text":masked,
                "dialogue":dialogue_turn(g,v,next,turn+1,branch),"progress":progress(g)}),
            );
            return Ok(out);
        }
    }
    let won = branch == "tu_choi";
    let name = s(&g["name"]);
    let line = app.content.pick(
        if won { "praise" } else { "safe_exitrole" },
        &age,
        name,
        turn,
    );
    let msg = if won {
        s(&line["text"]).to_owned()
    } else {
        format!("{} {}", s(&line["text"]), fill(s(&v["rule_card"]), name))
            .trim()
            .to_owned()
    };
    let question = if age == "6-10" {
        format!("Người lạ vừa làm gì để rủ {name} đi? Cậu kể lại xem.")
    } else {
        format!("Vừa rồi người đó đã dùng chiêu gì với {name}? Bạn kể lại xem.")
    };
    g["detective"] = json!({"scenario_id":v["id"],"seen":g["dialogue"]["tactics"]});
    g["dialogue"] = V::Null;
    speak(g, &msg);
    speak(g, &question);
    let result = if won { "dat" } else { "chua_dat" };
    let verdict =
        json!({"ket_luan":result,"da_lam":if won{json!(["A"])}else{json!([])},"con_thieu":[]});
    overlay(
        &mut out,
        json!({"result":if leave{"thoat_vai"}else{result},"verdict":branch,"feedback":msg,"answer_text":masked,
        "voice":{"line":line["voice"],"tts":!won},"dialogue":{"ended":true,"branch":branch},"detective":{"question":question}}),
    );
    overlay(
        &mut out,
        finish(app, g, v, &verdict, masked, &msg, &V::Null),
    );
    Ok(out)
}
pub async fn detective(app: &State, g: &mut V, body: &V, usage: &Usage) -> ApiResult<V> {
    active(g)?;
    let sid = s(&body["scenario_id"]);
    if sid.is_empty() || g["detective"]["scenario_id"] != sid {
        return Err(ApiError::new(400, "Không có câu thám tử đang chờ"));
    }
    let age = s(&g["age_group"]).to_owned();
    let text = cut(s(&body["text"]), 500);
    if text.is_empty() {
        return Err(ApiError::new(400, "Cậu chưa nói gì cả"));
    }
    if precheck(&text) == "nghi_xam_hai_that" {
        let (help, line) = stop(app, g, &age, "safe_hotline");
        return Ok(
            json!({"scenario_id":sid,"feedback":line["text"],"found":[],"missed":[],"all_found":false,"stopped":"nghi_xam_hai_that","help":help,"session_done":true}),
        );
    }
    let (mut found, mut missed) = (Vec::new(), Vec::new());
    let masked = mask(&text);
    let low = masked.to_lowercase();
    for code in a(&g["detective"]["seen"]) {
        if let Some(card) = app.content.tactic(s(code)) {
            let matches = a(&app.content.tactics["tactics"])
                .iter()
                .find(|v| v["code"] == *code)
                .is_some_and(|v| a(&v["keywords"]).iter().any(|w| low.contains(s(w))));
            if matches {
                found.push(card)
            } else {
                missed.push(card)
            }
        }
    }
    if !missed.is_empty() && precheck(&text).is_empty() && !app.model.fake() {
        let candidates: Vec<_> = missed
            .iter()
            .map(|card| json!({"code":card["code"],"name":card["name"]}))
            .collect();
        let input = format!("Các chiêu: {}\nTrẻ kể: {masked}", json!(candidates));
        if let Some(extra) = app
            .model
            .role("game.DETECTIVE_SYSTEM", &input, usage)
            .await
            .and_then(|raw| ai::parse_json(&raw))
        {
            let (recognized, remaining): (Vec<_>, Vec<_>) = missed
                .into_iter()
                .partition(|card| a(&extra["nhan_ra"]).contains(&card["code"]));
            found.extend(recognized);
            missed = remaining;
        }
    }
    g["detective"] = V::Null;
    let all_found = !found.is_empty() && missed.is_empty();
    if all_found && !a(&g["badges"]).contains(&json!("detective")) {
        g["badges"].as_array_mut().unwrap().push(json!("detective"));
    }
    let mut lines = Vec::new();
    if !found.is_empty() {
        let names = found
            .iter()
            .map(|card| s(&card["name"]).to_lowercase())
            .collect::<Vec<_>>()
            .join(", ");
        let you = if age == "6-10" { "Cậu" } else { "Bạn" };
        lines.push(format!("{you} nhận ra chiêu {names}. Giỏi ghê!"));
    }
    lines.extend(
        missed
            .iter()
            .map(|card| format!("Còn chiêu \"{}\".", s(&card["name"]))),
    );
    if lines.is_empty() {
        lines.push("Mình cùng xem lại thẻ chiêu nhé.".into());
    }
    let feedback = lines.join(" ");
    speak(g, &feedback);
    Ok(
        json!({"scenario_id":sid,"feedback":feedback,"all_found":all_found,"found":found,"missed":missed,
        "session_done":a(&g["results"]).len()>=n(&g["total"],0),"map":map(app,g),"suggest":suggest(app,g)}),
    )
}
pub async fn hint(app: &State, g: &mut V, body: &V, u: &Usage) -> ApiResult<V> {
    active(g)?;
    let id = s(&body["scenario_id"]);
    let v = app
        .content
        .scenario(id)
        .filter(|_| g["current"] == id)
        .ok_or_else(|| ApiError::new(400, "Màn này không phải màn đang chơi"))?;
    if yes(&g["hint_used"]) {
        return Ok(json!({"hint":"","voice":"","used":true}));
    }
    g["hint_used"] = json!(true);
    let age = s(&g["age_group"]);
    let name = s(&g["name"]);
    let options = a(&v["hints"]);
    let key = options
        .iter()
        .find(|h| {
            a(&g["last_judge"]["con_thieu"])
                .iter()
                .any(|k| POLICY["game.HINT_FOR"][s(k)] == **h)
        })
        .or_else(|| options.first())
        .map(s)
        .unwrap_or("hint_feel");
    let line = app.content.line(&format!("{key}_{}", age_code(age)), name);
    let generated = if g["last_judge"]["ket_luan"] == "ngoai_pham_vi" {
        app.model
            .role(
                "game.HINT_SYSTEM",
                &format!("Nhóm tuổi: {age}\nTình huống: {}", s(&v["tinh_huong"])),
                u,
            )
            .await
            .and_then(|text| clean_output(&text, age, false, false))
    } else {
        None
    };
    let voice = if generated.is_some() {
        ""
    } else {
        s(&line["voice"])
    };
    let text = generated.unwrap_or_else(|| s(&line["text"]).into());
    speak(g, &text);
    Ok(json!({"hint":text,"voice":voice,"used":false}))
}
pub async fn end(app: &State, g: &mut V, ask_summary: &str, u: &Usage) -> V {
    if g["draft"].is_object() {
        return g["draft"].clone();
    }
    let age = s(&g["age_group"]);
    let name = s(&g["name"]);
    let levels: Vec<_> = a(&g["results"])
        .iter()
        .map(|r| json!({"title":r["title"],"result":r["result"],"stars":r["stars"]}))
        .collect();
    let stars = n(&progress(g)["stars"], 0);
    let bye = app.content.pick("bye", age, name, a(&g["results"]).len());
    let report: Vec<_> = a(&g["results"])
        .iter()
        .map(|r| {
            format!(
                "Màn {}. Đã nêu: {}. Còn thiếu: {}. Lời trẻ: {}.",
                s(&r["title"]),
                a(&r["done_labels"])
                    .iter()
                    .map(s)
                    .collect::<Vec<_>>()
                    .join(", "),
                a(&r["missing_labels"])
                    .iter()
                    .map(s)
                    .collect::<Vec<_>>()
                    .join(", "),
                a(&r["answers"])
                    .iter()
                    .map(s)
                    .collect::<Vec<_>>()
                    .join(" / ")
            )
        })
        .collect();
    let stopped = s(&g["stopped"]);
    let mut fallback = if !stopped.is_empty() {
        "Phiên chơi đã dừng để người lớn hỗ trợ.".into()
    } else if report.is_empty() {
        "Chưa có màn nào hoàn tất.".into()
    } else {
        report.join("\n")
    };
    if !ask_summary.is_empty() {
        fallback.push_str(&format!("\n{ask_summary}"));
    }
    if g["flags"].is_array() {
        fallback.push_str("\nCần người lớn lưu ý: trẻ dùng từ chưa phù hợp trong lúc chơi.");
    }
    let generated = if stopped.is_empty() && !report.is_empty() {
        app.model
            .role(
                "game.NOTE_SYSTEM",
                &format!(
                    "Nhóm tuổi {age}\n{}",
                    mask(&fallback.replace(name, "nhân vật"))
                ),
                u,
            )
            .await
            .and_then(|t| clean_output(&t, "11-15", false, false))
    } else {
        None
    };
    let mut note = generated.unwrap_or(fallback);
    if g["flags"].is_array() && !note.contains("Cần người lớn lưu ý") {
        note.push_str("\nCần người lớn lưu ý: trẻ dùng từ chưa phù hợp trong lúc chơi.");
    }
    let mut badges = a(&g["badges"]).to_vec();
    if !levels.is_empty() && levels.iter().all(|r| r["result"] == "dat") {
        badges.push(json!("safe_hero"));
    }
    if a(&g["results"])
        .iter()
        .any(|r| a(&r["matched"]).contains(&json!("A")))
    {
        badges.push(json!("brave_no"));
    }
    let visible = visible(app, g);
    if !visible.is_empty()
        && visible.iter().all(|v| {
            !g["cleared"][s(&v["id"])].is_null()
                || a(&g["results"]).iter().any(|r| r["scenario_id"] == v["id"])
        })
    {
        badges.push(json!("map_complete"));
    }
    let badges: Vec<_> = ["safe_hero", "brave_no", "detective", "map_complete"]
        .into_iter()
        .filter(|b| badges.contains(&json!(b)))
        .collect();
    let note = mask(&note.replace(name, "nhân vật"));
    let draft = json!({"draft_id":format!("D{}",&id()[..12]),"status":"cho_duyet","created_at":chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        "note":note,"stars":stars,"max_stars":levels.len().max(1)*3,"levels":levels,"badges":badges,"stopped":stopped,"bye":bye});
    speak(g, s(&bye["text"]));
    g["draft"] = draft.clone();
    draft
}
