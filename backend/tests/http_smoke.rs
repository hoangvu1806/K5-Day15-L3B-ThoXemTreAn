use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};

struct Server {
    process: Child,
    db: PathBuf,
    base: String,
    http: Client,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = std::fs::remove_file(&self.db);
    }
}
impl Server {
    async fn start() -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let db = std::env::temp_dir().join(format!("growsafe-test-{}.db", uuid::Uuid::new_v4()));
        let process = Command::new(env!("CARGO_BIN_EXE_growsafe"))
            .args(["serve"])
            .current_dir(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".."))
            .env("GROWSAFE_DB", &db)
            .env("MODEL_PROVIDER", "fake")
            .env("DATABASE_URL", "")
            .env("REDIS_URL", "")
            .env("PORT", port.to_string())
            .env("GROWSAFE_BIND", "127.0.0.1")
            .env("GROWSAFE_DATA_DIR", "data")
            .env("GROWSAFE_AI_RATE_LIMIT", "100")
            .env("GROWSAFE_SHOW_DRAFT_SCENES", "0")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let mut server = Self {
            process,
            db,
            base: format!("http://127.0.0.1:{port}"),
            http: Client::builder()
                .timeout(Duration::from_secs(8))
                .build()
                .unwrap(),
        };
        for _ in 0..100 {
            if let Ok(response) = server
                .http
                .get(format!("{}/health", server.base))
                .send()
                .await
            {
                assert_eq!(response.status(), StatusCode::OK);
                return server;
            }
            assert!(
                server.process.try_wait().unwrap().is_none(),
                "server exited at startup"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("server did not start");
    }
    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Value,
        token: &str,
        status: u16,
    ) -> Value {
        let mut req = self
            .http
            .request(method.clone(), format!("{}{path}", self.base));
        if method != Method::GET {
            req = req.json(&body);
        }
        if !token.is_empty() {
            req = req.bearer_auth(token);
        }
        let response = req.send().await.unwrap();
        let code = response.status().as_u16();
        let result: Value = response.json().await.unwrap();
        assert_eq!(code, status, "{path}: {result}");
        result
    }
    async fn post(&self, path: &str, body: Value, token: &str) -> Value {
        self.request(Method::POST, path, body, token, 200).await
    }
}
fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

#[tokio::test]
async fn frontend_api_roundtrip() {
    let server = Server::start().await;
    assert_eq!(
        server.post("/api/help", json!({}), "").await["hotline"],
        "111"
    );
    let user = server
        .post(
            "/api/auth/register",
            json!({"username":"rust_smoke","password":"synthetic-example","consent":true}),
            "",
        )
        .await;
    let token = text(&user["token"]);
    let other = server
        .post(
            "/api/auth/register",
            json!({"username":"rust_other","password":"synthetic-example","consent":true}),
            "",
        )
        .await;
    let other = text(&other["token"]);
    let login = server
        .post(
            "/api/auth/login",
            json!({"username":"rust_smoke","password":"synthetic-example"}),
            "",
        )
        .await;
    assert!(login["token"].is_string());
    for age in ["6-10", "11-15"] {
        let start = server
            .post(
                "/api/session",
                json!({"age_group":age,"gender":"nu"}),
                token,
            )
            .await;
        let sid = &start["session_id"];
        assert!(!text(&start["greeting"]["text"]).is_empty());
        let level = json!({"session_id":sid,"location":start["suggest"]});
        server
            .request(Method::POST, "/api/level", level.clone(), other, 404)
            .await;
        let opened = server.post("/api/level", level, token).await;
        let scene = &opened["scenario"];
        assert_eq!(scene["draft"], false);
        let turn = json!({"session_id":sid,"scenario_id":scene["id"]});
        assert!(!text(&server.post("/api/hint", turn.clone(), token).await["hint"]).is_empty());
        let mut answer = turn;
        answer["text"] = json!("Tớ nói không, chạy về và kể với mẹ.");
        let response = server.post("/api/answer", answer.clone(), token).await;
        assert_eq!(response["result"], "ghi_nhan");
        assert_eq!(response["can_retry"], true);
        assert_eq!(
            server.post("/api/answer", answer, token).await["attempts_left"],
            1
        );
        let tts = json!({"session_id":sid,"text":response["feedback"],"role":"tin610"});
        server
            .request(Method::POST, "/api/tts", tts.clone(), other, 403)
            .await;
        server
            .request(Method::POST, "/api/tts", tts, token, 503)
            .await;
        let ask = server
            .post(
                "/api/ask/start",
                json!({"age_group":age,"session_id":sid}),
                token,
            )
            .await;
        let ask_id = &ask["ask_session_id"];
        let ask_answer = server
            .post(
                "/api/ask/message",
                json!({"ask_session_id":ask_id,"text":"Vùng đồ bơi là chỗ nào?"}),
                token,
            )
            .await;
        assert_eq!(ask_answer["remaining"], 9);
        assert!(!text(&ask_answer["topic_title"]).is_empty());
        assert_eq!(
            server
                .post("/api/ask/end", json!({"ask_session_id":ask_id}), token)
                .await["status"],
            "cho_duyet"
        );
        let draft = server
            .post("/api/session/end", json!({"session_id":sid}), token)
            .await;
        assert_eq!(draft["status"], "cho_duyet");
        assert!(text(&draft["note"]).contains(text(&ask_answer["topic_title"])));
        let scene_id = text(&scene["id"]);
        let progress = server
            .request(
                Method::PUT,
                "/api/progress",
                json!({"progress":{(age):{"cleared":{(scene_id):true}}}}),
                token,
                200,
            )
            .await;
        assert_eq!(progress["progress"][age]["cleared"][scene_id], true);
        let start = server
            .post(
                "/api/session",
                json!({"age_group":age,"gender":"nam"}),
                token,
            )
            .await;
        let sid = &start["session_id"];
        let opened = server
            .post(
                "/api/level",
                json!({"session_id":sid,"location":start["suggest"]}),
                token,
            )
            .await;
        let response = server
            .post(
                "/api/answer",
                json!({"session_id":sid,"scenario_id":opened["scenario"]["id"],
            "text":"Chú hay vào phòng con rồi sờ vào người con"}),
                token,
            )
            .await;
        assert_eq!(response["stopped"], "nghi_xam_hai_that");
        assert_eq!(response["help"]["hotline"], "111");
        assert_eq!(response["usage"]["model_calls"], 0);
    }
    assert_eq!(
        server.post("/api/auth/logout", json!({}), token).await["ok"],
        true
    );
    server
        .request(Method::GET, "/api/auth/me", Value::Null, token, 401)
        .await;
}
