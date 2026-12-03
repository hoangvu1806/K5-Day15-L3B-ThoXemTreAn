use crate::domain::*;
use anyhow::Result;
use redis::{
    AsyncCommands,
    aio::{ConnectionManager, ConnectionManagerConfig},
};
use serde_json::Value as V;
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

type Memory = HashMap<String, (Instant, V)>;
type Rates = HashMap<String, (Duration, VecDeque<Instant>)>;
pub struct Store {
    redis: Option<ConnectionManager>,
    memory: Mutex<Memory>,
    rates: Mutex<Rates>,
    locks: Mutex<HashMap<String, Weak<AsyncMutex<()>>>>,
    ttl: u64,
}

pub enum Lease {
    Local { _guard: OwnedMutexGuard<()> },
    Redis { key: String, token: String },
}

impl Store {
    pub async fn new() -> Result<Self> {
        let url = env("REDIS_URL", "");
        let redis = if url.is_empty() {
            None
        } else {
            Some(
                tokio::time::timeout(
                    Duration::from_secs(5),
                    ConnectionManager::new_with_config(
                        redis::Client::open(url)?,
                        ConnectionManagerConfig::new()
                            .set_connection_timeout(Duration::from_secs(3))
                            .set_response_timeout(Duration::from_secs(3)),
                    ),
                )
                .await??,
            )
        };
        Ok(Self {
            redis,
            memory: Default::default(),
            rates: Default::default(),
            locks: Default::default(),
            ttl: env("GROWSAFE_SESSION_TTL", "2700").parse::<u64>()?.max(1),
        })
    }
    fn key(key: &str) -> String {
        format!("gs:rust:v1:{key}")
    }
    pub async fn get(&self, key: &str) -> Result<Option<V>> {
        if let Some(mut redis) = self.redis.clone() {
            let value: Option<String> = redis.get(Self::key(key)).await?;
            return Ok(value
                .map(|value| serde_json::from_str(&value))
                .transpose()?);
        }
        let mut mem = self.memory.lock().unwrap();
        mem.retain(|_, (until, _)| *until > Instant::now());
        Ok(mem.get(key).map(|(_, v)| v.clone()))
    }
    pub async fn put(&self, key: &str, value: V) -> Result<()> {
        if let Some(mut redis) = self.redis.clone() {
            redis
                .set_ex::<_, _, ()>(Self::key(key), value.to_string(), self.ttl)
                .await?;
        } else {
            let mut mem = self.memory.lock().unwrap();
            mem.retain(|_, (until, _)| *until > Instant::now());
            mem.insert(
                key.into(),
                (Instant::now() + Duration::from_secs(self.ttl), value),
            );
        }
        Ok(())
    }
    pub async fn lock(&self, key: &str) -> Result<Option<Lease>> {
        if let Some(mut redis) = self.redis.clone() {
            let key = Self::key(&format!("lock:{key}"));
            let token = id();
            let result: Option<String> = redis::cmd("SET")
                .arg(&key)
                .arg(&token)
                .arg("NX")
                .arg("EX")
                .arg(180)
                .query_async(&mut redis)
                .await?;
            return Ok(result.map(|_| Lease::Redis { key, token }));
        }
        let lock = {
            let mut locks = self.locks.lock().unwrap();
            locks.retain(|_, v| v.strong_count() != 0);
            locks.get(key).and_then(Weak::upgrade).unwrap_or_else(|| {
                let lock = Arc::new(AsyncMutex::new(()));
                locks.insert(key.into(), Arc::downgrade(&lock));
                lock
            })
        };
        Ok(lock
            .try_lock_owned()
            .ok()
            .map(|_guard| Lease::Local { _guard }))
    }
    pub async fn commit(&self, key: &str, value: V, lease: &Lease) -> Result<()> {
        if let Lease::Redis { key: lock, token } = lease {
            let mut redis = self.redis.clone().unwrap();
            let committed: i32 = redis::Script::new("if redis.call('GET',KEYS[1]) ~= ARGV[1] then return 0 end redis.call('SET',KEYS[2],ARGV[2],'EX',ARGV[3]) return 1")
                .key(lock).key(Self::key(key)).arg(token).arg(value.to_string()).arg(self.ttl).invoke_async(&mut redis).await?;
            anyhow::ensure!(committed == 1, "session lease expired");
            return Ok(());
        }
        self.put(key, value).await
    }
    pub async fn unlock(&self, lease: Lease) {
        if let (Lease::Redis { key, token }, Some(mut redis)) = (lease, self.redis.clone()) {
            let _: redis::RedisResult<i32> = redis::Script::new("if redis.call('GET',KEYS[1]) == ARGV[1] then return redis.call('DEL',KEYS[1]) end return 0")
                .key(key).arg(token).invoke_async(&mut redis).await;
        }
    }
    pub async fn rate(&self, key: &str, limit: usize, window: u64) -> Result<bool> {
        self.rate_window(key, limit, window, true).await
    }
    pub async fn rate_window(
        &self,
        key: &str,
        limit: usize,
        window: u64,
        record: bool,
    ) -> Result<bool> {
        if limit == 0 {
            return Ok(true);
        }
        if let Some(mut redis) = self.redis.clone() {
            let ok: bool = redis::Script::new(
                "
                local t = redis.call('TIME')
                local now = t[1] * 1000 + math.floor(t[2] / 1000)
                redis.call('ZREMRANGEBYSCORE',KEYS[1],'-inf',now-ARGV[2]*1000)
                if redis.call('ZCARD',KEYS[1]) >= tonumber(ARGV[1]) then return 0 end
                if ARGV[4] == '1' then
                    redis.call('ZADD',KEYS[1],now,ARGV[3])
                    redis.call('EXPIRE',KEYS[1],ARGV[2])
                end
                return 1
            ",
            )
            .key(Self::key(&format!("rate:{key}")))
            .arg(limit)
            .arg(window)
            .arg(id())
            .arg(u8::from(record))
            .invoke_async(&mut redis)
            .await?;
            return Ok(ok);
        }
        let mut rates = self.rates.lock().unwrap();
        rates.retain(|_, (ttl, queue)| queue.back().is_some_and(|t| t.elapsed() < *ttl));
        let ttl = Duration::from_secs(window);
        let (_, queue) = rates
            .entry(key.into())
            .or_insert_with(|| (ttl, VecDeque::new()));
        queue.retain(|t| t.elapsed() < ttl);
        if queue.len() >= limit {
            return Ok(false);
        }
        if record {
            queue.push_back(Instant::now());
        }
        Ok(true)
    }
    pub async fn clear_rate(&self, key: &str) -> Result<()> {
        if let Some(mut redis) = self.redis.clone() {
            redis
                .del::<_, ()>(Self::key(&format!("rate:{key}")))
                .await?;
        } else {
            self.rates.lock().unwrap().remove(key);
        }
        Ok(())
    }
}
