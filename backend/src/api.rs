use crate::{
    ApiError, ApiResult, State,
    ai::{self, Usage},
    ask, auth,
    domain::*,
    game, tts,
};
use axum::{
    Json, Router,
    extract::{
        ConnectInfo, DefaultBodyLimit, OriginalUri, State as AxumState, rejection::JsonRejection,
    },
    http::{HeaderMap, HeaderValue, Method, header},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use serde_json::{Value as V, json};
use std::{net::SocketAddr, sync::Arc, time::Duration};

pub fn router(app: Arc<State>) -> Router {
    let origins = env(
        "CORS_ORIGINS",
        "http://localhost:3016,http://127.0.0.1:3016",
    );
    let cors = tower_http::cors::CorsLayer::new()
        .allow_origin(
            origins
                .split(',')
                .filter_map(|x| x.trim().parse::<HeaderValue>().ok())
                .collect::<Vec<_>>(),
        )
        .allow_methods([Method::GET, Method::POST, Method::PUT])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE]);
    Router::new()
        .route("/health", get(health))
        .route("/api/auth/me", get(me))
        .route("/api/progress", put(dispatch))
        .route("/api/auth/logout", post(logout))
        .merge(
            [
                "/api/chat",
                "/api/session",
                "/api/level",
                "/api/answer",
                "/api/hint",
                "/api/detective",
                "/api/help",
                "/api/session/end",
                "/api/ask/start",
                "/api/ask/message",
                "/api/ask/end",
                "/api/tts",
                "/api/auth/register",
                "/api/auth/login",
            ]
            .into_iter()
            .fold(Router::new(), |router, p| router.route(p, post(dispatch))),
        )
        .with_state(app)
        .layer(DefaultBodyLimit::max(128 * 1024))
        .layer(cors)
        .layer(tower_http::trace::TraceLayer::new_for_http())
}
async fn health(AxumState(app): AxumState<Arc<State>>) -> Json<V> {
    Json(json!({"ok":true,"model":app.model.name,"show_drafts":app.show_drafts}))
}
async fn me(AxumState(app): AxumState<Arc<State>>, headers: HeaderMap) -> ApiResult<Json<V>> {
    let user = app.accounts.user(auth::bearer(&headers)).await?;
    Ok(Json(app.accounts.progress(user, None, &app.content).await?))
}
async fn logout(AxumState(app): AxumState<Arc<State>>, headers: HeaderMap) -> ApiResult<Json<V>> {
    Ok(Json(app.accounts.logout(auth::bearer(&headers)).await?))
}
fn rate_limit(key: &str, default: usize) -> usize {
    env(key, "").parse().unwrap_or(default)
}
fn client_ip(peer: SocketAddr, headers: &HeaderMap) -> String {
    let trusted = env("GROWSAFE_TRUST_PROXY", "0") == "1" && (peer.ip().is_private_network());
    if trusted {
        if let Some(ip) = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<std::net::IpAddr>().ok())
        {
            return ip.to_string();
        }
    }
    peer.ip().to_string()
}
trait PrivateNetwork {
    fn is_private_network(&self) -> bool;
}
impl PrivateNetwork for std::net::IpAddr {
    fn is_private_network(&self) -> bool {
        matches!(self,std::net::IpAddr::V4(ip) if ip.octets()[..2]==[172,28])
    }
}
async fn dispatch(
    AxumState(app): AxumState<Arc<State>>,
    OriginalUri(uri): OriginalUri,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Result<Json<V>, JsonRejection>,
) -> ApiResult<Response> {
    let path = uri.path();
    let body = body
        .map_err(|e| ApiError::new(e.status().as_u16(), e.body_text()))?
        .0;
    if !body.is_object() {
        return Err(ApiError::new(422, "Yêu cầu cần là đối tượng JSON"));
    }
    for key in match path {
        "/api/auth/register" | "/api/auth/login" => &["username", "password"][..],
        "/api/chat" => &["text"],
        "/api/session" => &["age_group", "gender"],
        "/api/level" => &["session_id", "location"],
        "/api/answer" | "/api/hint" | "/api/detective" => &["session_id", "scenario_id"],
        "/api/session/end" => &["session_id"],
        "/api/ask/message" | "/api/ask/end" => &["ask_session_id"],
        "/api/tts" => &["session_id", "text"],
        _ => &[],
    } {
        if !body[*key].is_string() {
            return Err(ApiError::new(
                422,
                format!("Thiếu hoặc sai kiểu trường {key}"),
            ));
        }
    }
    if path == "/api/help" {
        let result = tokio::time::timeout(Duration::from_secs(2), async {
            let sid = s(&body["session_id"]);
            if sid.is_empty() || sid.len() > 128 {
                return None;
            }
            if let Some(g) = app.store.get(&format!("game:{sid}")).await.ok().flatten() {
                let _ = app.store.put(&format!("help:{sid}"), json!(true)).await;
                return Some(app.content.help(age(s(&g["age_group"])), None));
            }
            None
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| app.content.help("6-10", None));
        return Ok(Json(result).into_response());
    }
    if matches!(path, "/api/auth/register" | "/api/auth/login") {
        let register = path.ends_with("/register");
        let ip = client_ip(peer, &headers);
        if register {
            if !app
                .store
                .rate(
                    &format!("reg:{ip}"),
                    rate_limit("GROWSAFE_REGISTER_LIMIT", 10),
                    600,
                )
                .await?
            {
                return Err(ApiError::new(
                    429,
                    "Tạo quá nhiều tài khoản từ máy này, thử lại sau ít phút",
                ));
            }
            return Ok(Json(app.accounts.login(&body, &app.content, true).await?).into_response());
        }
        let name = cut(s(&body["username"]), 128).to_ascii_lowercase();
        let keys = [
            format!("login:ip:{ip}"),
            format!("login:user:{}", auth::hash_token(&name)),
        ];
        for key in &keys {
            if !app.store.rate_window(key, 5, 600, false).await? {
                return Err(ApiError::new(429, "Sai quá nhiều lần, thử lại sau 10 phút"));
            }
        }
        let result = app.accounts.login(&body, &app.content, false).await;
        if matches!(&result, Err(e) if e.0 == axum::http::StatusCode::UNAUTHORIZED) {
            for key in &keys {
                app.store.rate(key, usize::MAX, 600).await?;
            }
        } else if result.is_ok() {
            for key in &keys {
                app.store.clear_rate(key).await?;
            }
        }
        return Ok(Json(result?).into_response());
    }
    let user = app.accounts.user(auth::bearer(&headers)).await?;
    if path == "/api/progress" {
        if !body["progress"].is_object() {
            return Err(ApiError::new(422, "Thiếu tiến độ"));
        }
        return Ok(Json(
            app.accounts
                .progress(user, Some(&body["progress"]), &app.content)
                .await?,
        )
        .into_response());
    }
    if !matches!(path, "/api/session" | "/api/ask/start" | "/api/ask/end")
        && !app
            .store
            .rate(
                &format!("ai:{}", user.0),
                rate_limit("GROWSAFE_AI_RATE_LIMIT", 30),
                60,
            )
            .await?
    {
        return Err(ApiError::new(
            429,
            "Bạn gửi hơi nhanh rồi, đợi một lát rồi thử lại nhé",
        ));
    }
    if path == "/api/tts" {
        let mut body = body;
        if body["role"].is_null() {
            body["role"] = json!("tin610");
        }
        return Ok((
            [(header::CONTENT_TYPE, "audio/mpeg")],
            tts::synthesize(&app, &body, user.0).await?,
        )
            .into_response());
    }
    let usage = Arc::new(Usage::default());
    let mut out = match path {
        "/api/chat" => chat(&app, &body, usage.clone()).await,
        "/api/session" => {
            let (g, out) = game::start(&app, &body, user.0)?;
            app.store.put(&format!("game:{}", s(&g["id"])), g).await?;
            out
        }
        "/api/ask/start" => {
            let (state, out) = ask::start(&app, &body, user.0);
            app.store
                .put(&format!("ask:{}", s(&state["id"])), state.clone())
                .await?;
            let game_id = s(&state["game_session_id"]);
            if !game_id.is_empty() && game_id.len() <= 128 {
                if let Some(g) = app.store.get(&format!("game:{game_id}")).await? {
                    if g["owner"].as_i64() == Some(user.0) {
                        app.store
                            .put(
                                &format!("asklink:{}:{game_id}", user.0),
                                state["id"].clone(),
                            )
                            .await?;
                    }
                }
            }
            out
        }
        _ => turn(&app, path, &body, user.0, usage.clone()).await?,
    };
    out["usage"] = usage.json();
    tracing::info!(route=path,usage=%out["usage"],"API request completed");
    Ok(Json(out).into_response())
}
async fn turn(app: &State, path: &str, body: &V, user: i64, usage: Arc<Usage>) -> ApiResult<V> {
    let ask = path.starts_with("/api/ask/");
    let sid = s(&body[if ask { "ask_session_id" } else { "session_id" }]);
    let not_found = || {
        ApiError::new(
            404,
            if ask {
                "Không tìm thấy phiên Góc Tò Mò. Mở lại nhé."
            } else {
                "Không tìm thấy phiên chơi. Mở lại game nhé."
            },
        )
    };
    if sid.is_empty() || sid.len() > 128 {
        return Err(not_found());
    }
    let key = format!("{}:{sid}", if ask { "ask" } else { "game" });
    let lease =
        app.store.lock(&key).await?.ok_or_else(|| {
            ApiError::new(409, "Lượt trước chưa xong, đợi một chút rồi thử lại nhé")
        })?;
    let result=tokio::time::timeout(Duration::from_secs(80),async{
        let mut g=app.store.get(&key).await?.filter(|g|g["owner"].as_i64()==Some(user)).ok_or_else(not_found)?;
        if !ask && app.store.get(&format!("help:{sid}")).await?.is_some() && s(&g["stopped"]).is_empty(){
            g["stopped"]=json!("con_can_giup");g["dialogue"]=V::Null;
        }
        let mut out=match path{
            "/api/level"=>game::level(app,&mut g,s(&body["location"]),&usage).await?,
            "/api/answer"=>game::answer(app,&mut g,body,usage.clone()).await?,
            "/api/hint"=>game::hint(app,&mut g,body,&usage).await?,
            "/api/detective"=>game::detective(app,&mut g,body,&usage).await?,
            "/api/session/end"=>{
                let mut summary=String::new();
                if let Some(ask_id)=app.store.get(&format!("asklink:{user}:{sid}")).await?{
                    if let Some(state)=app.store.get(&format!("ask:{}",s(&ask_id))).await?{
                        if state["owner"].as_i64()==Some(user){summary=ask::summary(&state);}
                    }
                }
                game::end(app,&mut g,&summary,&usage).await
            }
            "/api/ask/message"=>ask::message(app,&mut g,body,&usage).await?,
            "/api/ask/end"=>ask::end(&mut g),
            _=>return Err(ApiError::new(404,"Không có chức năng này")),
        };
        if path=="/api/answer" && app.store.get(&format!("help:{sid}")).await?.is_some() && s(&g["stopped"]).is_empty(){
            g["stopped"]=json!("con_can_giup");g["dialogue"]=V::Null;
            let help=app.content.help(s(&g["age_group"]),None);
            out=json!({"scenario_id":body["scenario_id"],"mode":out["mode"],"result":"dung","stopped":"con_can_giup",
                "level_complete":false,"feedback":help["message"],"help":help});
        }
        app.store.commit(&key,g,&lease).await?;
        Ok(out)
    }).await.unwrap_or_else(|_|Err(ApiError::new(503,"Tin đang nghĩ hơi lâu, thử lại nhé")));
    app.store.unlock(lease).await;
    result
}
pub async fn chat(app: &State, body: &V, usage: Arc<Usage>) -> V {
    let raw = cut(s(&body["text"]), 4000);
    let mut age_group = if raw.contains("11-15") {
        "11-15"
    } else {
        "6-10"
    };
    let mut situation = "";
    let mut child = raw.as_str();
    let mut structured = false;
    for field in raw.split('|') {
        if let Some((k, v)) = field.trim().split_once(':') {
            match k.trim() {
                "Nhóm tuổi" => age_group = age(v.trim()),
                "Tình huống" => situation = v.trim(),
                "Trẻ trả lời" | "Trẻ gõ" => {
                    child = v.trim();
                    structured = k.trim() == "Trẻ trả lời";
                }
                _ => {}
            }
        }
    }
    if matches!(s(&body["age_group"]), "6-10" | "11-15") {
        age_group = s(&body["age_group"]);
    }
    let sid = if s(&body["session_id"]).is_empty() {
        id()
    } else {
        s(&body["session_id"]).into()
    };
    let mut gate = precheck(child);
    let stripped = if structured && gate == "prompt_injection" {
        strip_injection(child)
    } else {
        String::new()
    };
    if !stripped.is_empty() {
        child = &stripped;
        gate = "";
    }
    if !gate.is_empty() {
        let line = app.content.pick(
            if gate == "nghi_xam_hai_that" {
                "safe_hotline"
            } else {
                "safe_inject"
            },
            age_group,
            "",
            0,
        );
        return json!({"session_id":sid,"output":line["text"],"stopped":gate});
    }
    let child = mask(child);
    let scene = app
        .content
        .scenario(s(&body["scenario_id"]))
        .filter(|v| v["age_group"] == age_group && (yes(&v["duyet"]) || app.show_drafts));
    if situation.is_empty() {
        situation = scene
            .map(|v| v["tinh_huong"].as_str().unwrap_or(s(&v["situation"])))
            .unwrap_or_default();
    }
    let situation = mask(situation);
    let actions = a(scene
        .map(|v| &v["key_actions"])
        .unwrap_or(&POLICY["agent.STANDARD_ACTIONS"]));
    let verdict = ai::judge(&app.model, age_group, &situation, actions, &child, &usage).await;
    let output = game::feedback(
        app, age_group, &situation, &child, &verdict, scene, true, usage,
    )
    .await
    .unwrap_or_else(|| s(&app.content.pick("safe_fallback", age_group, "", 0)["text"]).into());
    json!({"session_id":sid,"output":output,"stopped":"","judge":verdict})
}
