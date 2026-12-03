use crate::{ApiError, ApiResult, domain::*};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value as V, json};
use sha2::{Digest, Sha256};
use sqlx::{Any, AnyPool, Row, Transaction, any::AnyPoolOptions};
use subtle::ConstantTimeEq;

const ROLES: &[&str] = &[
    "Mẹ",
    "Bố",
    "Bà",
    "Ông",
    "Cô chủ nhiệm",
    "Bác bảo vệ",
    "Cô y tế",
    "Anh chị lớn",
    "Cô chú trong nhà",
];
pub struct Accounts(pub AnyPool);

pub fn hash_token(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}
fn random<const N: usize>() -> ApiResult<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| ApiError::internal())?;
    Ok(bytes)
}
async fn hash(password: String, salt: Vec<u8>) -> ApiResult<[u8; 32]> {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let permit = SLOTS.acquire().await.map_err(|_| ApiError::internal())?;
    let result = tokio::task::spawn_blocking(move || {
        let mut hash = [0; 32];
        scrypt::scrypt(
            password.as_bytes(),
            &salt,
            &scrypt::Params::new(14, 8, 1, 32).unwrap(),
            &mut hash,
        )
        .map_err(|_| ApiError::internal())?;
        Ok(hash)
    })
    .await
    .map_err(|_| ApiError::internal())?;
    drop(permit);
    result
}
fn now() -> i64 {
    chrono::Utc::now().timestamp()
}
pub fn bearer(headers: &axum::http::HeaderMap) -> &str {
    let header = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    header
        .split_once(' ')
        .filter(|(kind, _)| kind.eq_ignore_ascii_case("bearer"))
        .map(|(_, value)| value.trim())
        .unwrap_or("")
}
impl Accounts {
    pub async fn open() -> anyhow::Result<Self> {
        sqlx::any::install_default_drivers();
        let url = env("DATABASE_URL", "");
        let postgres = !url.is_empty();
        let url = if postgres {
            url
        } else {
            let path = env("GROWSAFE_DB", "data/runtime/growsafe.db").replace('\\', "/");
            if let Some(parent) = std::path::Path::new(&path)
                .parent()
                .filter(|x| !x.as_os_str().is_empty())
            {
                std::fs::create_dir_all(parent)?;
            }
            sqlite_url(&path, "rwc")
        };
        let max = env("GROWSAFE_DB_POOL", "10").parse::<u32>()?.max(1);
        let pool = AnyPoolOptions::new()
            .max_connections(if postgres { max } else { 1 })
            .after_connect(move |conn, _| {
                Box::pin(async move {
                    if !postgres {
                        sqlx::query("PRAGMA foreign_keys=ON").execute(conn).await?;
                    }
                    Ok(())
                })
            })
            .connect(&url)
            .await?;
        let (pk, blob, int) = if postgres {
            ("BIGSERIAL PRIMARY KEY", "BYTEA", "BIGINT")
        } else {
            ("INTEGER PRIMARY KEY", "BLOB", "INTEGER")
        };
        for statement in [
            format!(
                "CREATE TABLE IF NOT EXISTS users (id {pk}, username TEXT NOT NULL UNIQUE, pw_hash {blob} NOT NULL, salt {blob} NOT NULL, created_at {int} NOT NULL, consent_at {int} NOT NULL)"
            ),
            format!(
                "CREATE TABLE IF NOT EXISTS logins (token_hash TEXT PRIMARY KEY, user_id {int} NOT NULL REFERENCES users(id) ON DELETE CASCADE, expires_at {int} NOT NULL)"
            ),
            format!(
                "CREATE TABLE IF NOT EXISTS items (user_id {int} NOT NULL REFERENCES users(id) ON DELETE CASCADE, age TEXT NOT NULL, kind TEXT NOT NULL, code TEXT NOT NULL, value TEXT NOT NULL DEFAULT '', PRIMARY KEY(user_id,age,kind,code))"
            ),
        ] {
            sqlx::query(&statement).execute(&pool).await?;
        }
        Ok(Self(pool))
    }
    pub async fn user(&self, token: &str) -> ApiResult<(i64, String)> {
        if token.is_empty() {
            return Err(ApiError::new(401, "Chưa đăng nhập"));
        }
        sqlx::query_as("SELECT CAST(u.id AS BIGINT), u.username FROM logins l JOIN users u ON u.id=l.user_id WHERE token_hash=$1 AND expires_at >= $2")
            .bind(hash_token(token)).bind(now()).fetch_optional(&self.0).await?
            .ok_or_else(||ApiError::new(401,"Phiên đăng nhập đã hết hạn, đăng nhập lại nhé"))
    }
    pub async fn login(&self, body: &V, contents: &Content, register: bool) -> ApiResult<V> {
        let username = s(&body["username"]).trim().to_ascii_lowercase();
        let password: String = s(&body["password"]).chars().take(128).collect();
        let user_id = if register {
            if !(3..=20).contains(&username.len())
                || !username
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._".contains(&c))
            {
                return Err(ApiError::new(
                    400,
                    "Tên đăng nhập dài 3-20 ký tự, chỉ gồm chữ không dấu, số, dấu chấm, gạch dưới",
                ));
            }
            if !(8..=128).contains(&s(&body["password"]).chars().count()) {
                return Err(ApiError::new(400, "Mật khẩu cần ít nhất 8 ký tự"));
            }
            if !yes(&body["consent"]) {
                return Err(ApiError::new(
                    400,
                    "Người lớn cần đồng ý trước khi tạo tài khoản",
                ));
            }
            let salt = random::<16>()?.to_vec();
            let hash = hash(password, salt.clone()).await?;
            let mut tx = self.0.begin().await?;
            let user_id = sqlx::query_scalar("INSERT INTO users(username,pw_hash,salt,created_at,consent_at) VALUES ($1,$2,$3,$4,$4) RETURNING CAST(id AS BIGINT)")
                .bind(&username).bind(hash.to_vec()).bind(salt).bind(now()).fetch_one(&mut *tx).await
                .map_err(|e| if e.as_database_error().is_some_and(|x|x.is_unique_violation()) {
                    ApiError::new(409,"Tên đăng nhập này đã có người dùng")
                } else { ApiError::from(e) })?;
            return self.issue(tx, user_id, &username, body, contents).await;
        } else {
            let row: Option<(i64, Vec<u8>, Vec<u8>)> = sqlx::query_as(
                "SELECT CAST(id AS BIGINT),pw_hash,salt FROM users WHERE username=$1",
            )
            .bind(&username)
            .fetch_optional(&self.0)
            .await?;
            let salt = row
                .as_ref()
                .map(|r| r.2.clone())
                .unwrap_or_else(|| vec![b'x'; 16]);
            let candidate = hash(password, salt).await?;
            let row = row
                .filter(|r| bool::from(candidate.as_slice().ct_eq(r.1.as_slice())))
                .ok_or_else(|| ApiError::new(401, "Sai tên đăng nhập hoặc mật khẩu"))?;
            row.0
        };
        self.issue(self.0.begin().await?, user_id, &username, body, contents)
            .await
    }
    async fn issue(
        &self,
        mut tx: Transaction<'_, Any>,
        user_id: i64,
        username: &str,
        body: &V,
        contents: &Content,
    ) -> ApiResult<V> {
        let token = URL_SAFE_NO_PAD.encode(random::<32>()?);
        let now = now();
        sqlx::query("DELETE FROM logins WHERE expires_at < $1")
            .bind(now)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO logins(token_hash,user_id,expires_at) VALUES($1,$2,$3)")
            .bind(hash_token(&token))
            .bind(user_id)
            .bind(now + 30 * 86400)
            .execute(&mut *tx)
            .await?;
        merge(&mut tx, user_id, &body["progress"], contents).await?;
        let mut account = account(&mut tx, user_id, username, contents).await?;
        tx.commit().await?;
        account["token"] = json!(token);
        Ok(account)
    }
    pub async fn logout(&self, token: &str) -> ApiResult<V> {
        if !token.is_empty() {
            sqlx::query("DELETE FROM logins WHERE token_hash=$1")
                .bind(hash_token(token))
                .execute(&self.0)
                .await?;
        }
        Ok(json!({"ok":true}))
    }
    pub async fn progress(
        &self,
        user: (i64, String),
        incoming: Option<&V>,
        contents: &Content,
    ) -> ApiResult<V> {
        let mut tx = self.0.begin().await?;
        if let Some(progress) = incoming {
            merge(&mut tx, user.0, progress, contents).await?;
        }
        let result = account(&mut tx, user.0, &user.1, contents).await?;
        tx.commit().await?;
        Ok(result)
    }
}
pub fn sqlite_url(path: &str, mode: &str) -> String {
    let path = path
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23");
    format!("sqlite:{path}?mode={mode}")
}
async fn merge(tx: &mut Transaction<'_, Any>, id: i64, incoming: &V, c: &Content) -> ApiResult<()> {
    for age in ["6-10", "11-15"] {
        let p = &incoming[age];
        let mut items = Vec::new();
        for (field, kind, max) in [
            ("cleared", "cleared", 500),
            ("rules", "rule", 200),
            ("tactics", "tactic", 200),
        ] {
            for (code, value) in p[field].as_object().into_iter().flatten().take(max) {
                let valid = match kind {
                    "cleared" => c
                        .scenario(code)
                        .is_some_and(|scene| scene["age_group"] == age),
                    "rule" => c.rule(code, age).is_some(),
                    _ => c.tactic(code).is_some(),
                };
                if valid {
                    items.push((
                        kind,
                        code.clone(),
                        if kind == "cleared" {
                            if yes(value) { "1" } else { "0" }
                        } else {
                            ""
                        },
                    ));
                }
            }
        }
        let hand = a(&p["hand"]);
        if hand.iter().any(|v| ROLES.contains(&s(v))) {
            for index in 0..5 {
                let role = hand
                    .get(index)
                    .map(s)
                    .filter(|r| ROLES.contains(r))
                    .unwrap_or("");
                items.push(("hand", index.to_string(), role));
            }
        }
        for (kind, code, value) in items {
            sqlx::query("INSERT INTO items(user_id,age,kind,code,value) VALUES($1,$2,$3,$4,$5) ON CONFLICT(user_id,age,kind,code) DO UPDATE SET value=CASE WHEN excluded.kind='cleared' AND items.value > excluded.value THEN items.value ELSE excluded.value END")
                .bind(id).bind(age).bind(kind).bind(code).bind(value).execute(&mut **tx).await?;
        }
    }
    Ok(())
}
async fn account(
    tx: &mut Transaction<'_, Any>,
    id: i64,
    username: &str,
    c: &Content,
) -> ApiResult<V> {
    let empty = json!({"cleared":{},"rules":{},"tactics":{},"hand":["","","","",""]});
    let mut progress = json!({"6-10":empty,"11-15":empty});
    let rows = sqlx::query("SELECT age,kind,code,value FROM items WHERE user_id=$1")
        .bind(id)
        .fetch_all(&mut **tx)
        .await?;
    for row in rows {
        let age: &str = row.try_get(0)?;
        let kind: &str = row.try_get(1)?;
        let code: &str = row.try_get(2)?;
        let value: &str = row.try_get(3)?;
        if progress[age].is_null() {
            continue;
        }
        match kind {
            "cleared" => progress[age]["cleared"][code] = json!(value == "1"),
            "rule" => {
                if let Some(card) = c.rule(code, age) {
                    progress[age]["rules"][code] = card;
                }
            }
            "tactic" => {
                if let Some(card) = c.tactic(code) {
                    progress[age]["tactics"][code] = card;
                }
            }
            "hand" => {
                if let Ok(i) = code.parse::<usize>() {
                    if i < 5 {
                        progress[age]["hand"][i] = json!(value);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(json!({"username":username,"progress":progress}))
}
