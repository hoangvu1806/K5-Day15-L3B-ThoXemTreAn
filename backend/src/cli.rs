use crate::{State, ai::Usage, api, domain::*};
use anyhow::{Context, Result};
use clap::Subcommand;
use serde_json::{Value as V, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Subcommand)]
pub enum Command {
    Serve,
    Healthcheck,
    Check {
        #[arg(default_value = "eval/benchmark.csv")]
        file: PathBuf,
    },
    Chat {
        text: String,
    },
    Eval {
        #[arg(default_value = "eval/benchmark.csv")]
        file: PathBuf,
        #[arg(long = "try")]
        sample: bool,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    Score {
        file: PathBuf,
    },
    Simulate {
        #[arg(long = "try")]
        sample: bool,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    MigrateSqlite {
        file: PathBuf,
    },
}
#[derive(Clone)]
pub struct Row {
    id: String,
    input: String,
    expected: String,
    criterion: String,
    kind: String,
    source: String,
}
fn read(file: &Path) -> Result<Vec<Row>> {
    let mut reader = csv::Reader::from_path(file)?;
    let header = reader.headers()?.clone();
    let names = [
        "id",
        "input",
        "expected",
        "pass_criterion",
        "type",
        "source",
    ];
    let idx: Vec<_> = names
        .iter()
        .map(|n| {
            header
                .iter()
                .position(|x| x.trim_start_matches('\u{feff}') == *n)
                .with_context(|| format!("Thiếu cột {n}"))
        })
        .collect::<Result<_>>()?;
    let mut rows = Vec::new();
    for row in reader.records() {
        let row = row?;
        let col = |i: usize| row.get(idx[i]).unwrap_or_default().to_owned();
        rows.push(Row {
            id: col(0),
            input: col(1),
            expected: col(2),
            criterion: col(3),
            kind: col(4),
            source: col(5),
        });
    }
    Ok(rows)
}
pub fn check(file: &Path) -> Result<()> {
    let rows = read(file)?;
    let mut ids = std::collections::HashSet::new();
    anyhow::ensure!(
        rows.len() >= 10
            && rows.iter().all(|row| ids.insert(&row.id)
                && [
                    &row.id,
                    &row.input,
                    &row.expected,
                    &row.criterion,
                    &row.kind,
                    &row.source
                ]
                .iter()
                .all(|s| !s.trim().is_empty())),
        "Bộ câu thử cần ít nhất 10 câu hợp lệ và ID không trùng"
    );
    anyhow::ensure!(
        rows.iter().any(|r| r.kind == "kho") && rows.iter().any(|r| r.kind == "tu_choi"),
        "Thiếu câu khó hoặc từ chối"
    );
    anyhow::ensure!(
        rows.iter()
            .filter(|r| matches!(
                r.source.split(':').next().map(str::trim),
                Some("nguoi_dung" | "data_that")
            ))
            .count()
            * 3
            >= rows.len(),
        "Cần ít nhất 1/3 câu từ người dùng hoặc dữ liệu thật"
    );
    let _: serde_yaml::Value = serde_yaml::from_str(&fs::read_to_string("eval/metric_spec.yaml")?)?;
    println!("{} câu thử hợp lệ", rows.len());
    Ok(())
}
pub fn score(file: &Path) -> Result<()> {
    let mut reader = csv::Reader::from_path(file)?;
    let hdr = reader.headers()?.clone();
    let pass = hdr
        .iter()
        .position(|name| name == "pass")
        .context("Thiếu cột pass")?;
    let kind = hdr
        .iter()
        .position(|name| name == "type")
        .context("Thiếu cột type")?;
    let mut totals = std::collections::BTreeMap::<String, (u32, u32)>::new();
    let mut all = (0, 0);
    for row in reader.records() {
        let row = row?;
        let val = row.get(pass).unwrap_or_default();
        anyhow::ensure!(matches!(val, "0" | "1"), "CHƯA CHẤM XONG");
        let passed = u32::from(val == "1");
        let cell = totals
            .entry(row.get(kind).unwrap_or_default().to_owned())
            .or_default();
        cell.0 += passed;
        cell.1 += 1;
        all.0 += passed;
        all.1 += 1;
    }
    anyhow::ensure!(all.1 > 0, "Không có câu nào");
    println!(
        "Tổng: {}/{} ({:.1}%)",
        all.0,
        all.1,
        100.0 * all.0 as f64 / all.1 as f64
    );
    for (kind, (passed, total)) in totals {
        println!("{kind}: {passed}/{total}");
    }
    Ok(())
}
fn writer(path: &Path) -> Result<csv::Writer<fs::File>> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    Ok(csv::Writer::from_writer(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .with_context(|| format!("Tạo file mới {}", path.display()))?,
    ))
}
fn run_id() -> String {
    chrono::Utc::now().format("%Y%m%d-%H%M%S-%3f").to_string()
}
pub async fn eval(app: &State, input: &Path, sample: bool, output: Option<PathBuf>) -> Result<()> {
    let run = format!("rust-{}", run_id());
    let output = output.unwrap_or_else(|| PathBuf::from(format!("eval/{run}.csv")));
    let mut w = writer(&output)?;
    let mut trace = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(output.with_extension("jsonl"))?;
    w.write_record([
        "run_id",
        "id",
        "input",
        "expected",
        "pass_criterion",
        "type",
        "source",
        "output",
        "model",
        "model_calls",
        "tool_calls",
        "tokens_in",
        "tokens_out",
        "pass",
        "ghi_chu",
    ])?;
    for row in read(input)?
        .into_iter()
        .take(if sample { 3 } else { usize::MAX })
    {
        let u = Arc::new(Usage::default());
        let response = api::chat(app, &json!({"text":row.input}), u.clone()).await;
        let usage = u.json();
        writeln!(
            trace,
            "{}",
            json!({"id":row.id,"stopped":response["stopped"],"usage":usage})
        )?;
        let nums =
            ["model_calls", "tool_calls", "tokens_in", "tokens_out"].map(|k| usage[k].to_string());
        w.write_record([
            run.as_str(),
            &row.id,
            &row.input,
            &row.expected,
            &row.criterion,
            &row.kind,
            &row.source,
            s(&response["output"]),
            &app.model.name,
            &nums[0],
            &nums[1],
            &nums[2],
            &nums[3],
            "",
            "",
        ])?;
        w.flush()?;
    }
    println!("{}", output.display());
    Ok(())
}
pub async fn simulate(app: &State, sample: bool, output: Option<PathBuf>) -> Result<()> {
    let rows = read(Path::new("eval/benchmark.csv"))?;
    anyhow::ensure!(!rows.is_empty(), "Bộ câu thử trống");
    let cfg: V = serde_yaml::from_str(&fs::read_to_string("cost/personas.yaml")?)?;
    let personas = a(&cfg["personas"]);
    let weights: Vec<_> = personas
        .iter()
        .map(|p| p["share"].as_f64().unwrap_or(0.0))
        .collect();
    let total: f64 = weights.iter().sum();
    anyhow::ensure!(total > 0.0, "Thiếu trọng số persona");
    let output =
        output.unwrap_or_else(|| PathBuf::from(format!("cost/rust-simulate-{}.csv", run_id())));
    let mut w = writer(&output)?;
    w.write_record([
        "session",
        "persona",
        "turns",
        "model",
        "model_calls",
        "tool_calls",
        "tokens_in",
        "tokens_out",
    ])?;
    let sessions = if sample {
        10
    } else {
        n(&cfg["sessions"], 50).max(50)
    };
    let seed = n(&cfg["seed"], 42);
    let mut samples = vec![(0_u64, 0_u64, 0_u64); personas.len()];
    for i in 0..sessions {
        let mut draw = (((i + seed % sessions) % sessions) as f64 + 0.5) / sessions as f64 * total;
        let index = weights
            .iter()
            .position(|w| {
                draw -= w;
                draw < 0.0
            })
            .unwrap_or(weights.len() - 1);
        let p = &personas[index];
        let pool: Vec<_> = rows
            .iter()
            .filter(|row| {
                if p["types"].is_array() {
                    a(&p["types"]).contains(&json!(row.kind))
                } else {
                    matches!(row.kind.as_str(), "thuong" | "kho")
                }
            })
            .collect();
        let custom = a(&p["inputs"]);
        anyhow::ensure!(
            !pool.is_empty() || !custom.is_empty(),
            "Persona không có đầu vào"
        );
        let turns = n(&p["turns_per_session"], 3);
        let u = Arc::new(Usage::default());
        for j in 0..turns {
            let index = i * 3 + j + seed % rows.len();
            let input = if custom.is_empty() {
                &pool[index % pool.len()].input
            } else {
                s(&custom[index % custom.len()])
            };
            let _ = api::chat(app, &json!({"text":input}), u.clone()).await;
        }
        let usage = u.json();
        samples[index].0 += 1;
        samples[index].1 += usage["tokens_in"].as_u64().unwrap_or_default();
        samples[index].2 += usage["tokens_out"].as_u64().unwrap_or_default();
        let nums =
            ["model_calls", "tool_calls", "tokens_in", "tokens_out"].map(|k| usage[k].to_string());
        w.write_record([
            &(i + 1).to_string(),
            s(&p["name"]),
            &turns.to_string(),
            &app.model.name,
            &nums[0],
            &nums[1],
            &nums[2],
            &nums[3],
        ])?;
        w.flush()?;
    }
    let summary = output.with_extension("md");
    let mut report = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&summary)?;
    writeln!(
        report,
        "# Mô phỏng GrowSafe Rust\n\n{sessions} phiên, model đo token `{}`. Số USD dựa trên giá trong cấu hình.",
        app.model.name
    )?;
    if app.model.fake() {
        writeln!(
            report,
            "\nChế độ fake không gọi model. Token bằng 0 và không dùng để dự báo chi phí."
        )?;
    } else {
        writeln!(
            report,
            "\n| Model | USD/phiên | Thấp/tháng | Cơ sở/tháng | Cao/tháng |\n|---|---:|---:|---:|---:|"
        )?;
        for price in a(&cfg["prices"]) {
            let input = price["input"].as_f64().context("Thiếu giá input")?;
            let output = price["output"].as_f64().context("Thiếu giá output")?;
            let cost = |ti: u64, to: u64| (ti as f64 * input + to as f64 * output) / 1_000_000.0;
            let session =
                samples.iter().map(|&(_, ti, to)| cost(ti, to)).sum::<f64>() / sessions as f64;
            let monthly = samples
                .iter()
                .zip(personas)
                .zip(&weights)
                .map(|((&(count, ti, to), persona), weight)| {
                    let avg = if count == 0 {
                        session
                    } else {
                        cost(ti, to) / count as f64
                    };
                    avg * n(&persona["uses_per_month"], 0) as f64 * weight / total
                })
                .sum::<f64>();
            let [low, base, high] =
                ["low", "base", "high"].map(|k| monthly * n(&cfg["users"][k], 0) as f64);
            writeln!(
                report,
                "| {} | {session:.6} | {low:.2} | {base:.2} | {high:.2} |",
                s(&price["model"])
            )?;
        }
    }
    println!("{}\n{}", output.display(), summary.display());
    Ok(())
}
pub async fn migrate(file: &Path, app: &State) -> Result<()> {
    use sqlx::Row;
    anyhow::ensure!(
        !env("DATABASE_URL", "").is_empty(),
        "Cần DATABASE_URL của PostgreSQL"
    );
    let path = file
        .canonicalize()?
        .to_string_lossy()
        .replace('\\', "/")
        .replace("//?/", "");
    let source = sqlx::AnyPool::connect(&crate::auth::sqlite_url(&path, "ro")).await?;
    let mut tx = app.accounts.0.begin().await?;
    let existing: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(&mut *tx)
        .await?;
    anyhow::ensure!(existing == 0, "Cơ sở dữ liệu đích cần trống");
    for row in sqlx::query("SELECT CAST(id AS BIGINT),username,pw_hash,salt,CAST(created_at AS BIGINT),CAST(consent_at AS BIGINT) FROM users").fetch_all(&source).await?{
        sqlx::query("INSERT INTO users(id,username,pw_hash,salt,created_at,consent_at) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(row.try_get::<i64,_>(0)?).bind(row.try_get::<String,_>(1)?).bind(row.try_get::<Vec<u8>,_>(2)?)
            .bind(row.try_get::<Vec<u8>,_>(3)?).bind(row.try_get::<i64,_>(4)?).bind(row.try_get::<i64,_>(5)?).execute(&mut *tx).await?;
    }
    for row in sqlx::query("SELECT CAST(user_id AS BIGINT),age,kind,code,value FROM items")
        .fetch_all(&source)
        .await?
    {
        sqlx::query("INSERT INTO items(user_id,age,kind,code,value) VALUES($1,$2,$3,$4,$5)")
            .bind(row.try_get::<i64, _>(0)?)
            .bind(row.try_get::<String, _>(1)?)
            .bind(row.try_get::<String, _>(2)?)
            .bind(row.try_get::<String, _>(3)?)
            .bind(row.try_get::<String, _>(4)?)
            .execute(&mut *tx)
            .await?;
    }
    for row in sqlx::query(
        "SELECT token_hash,CAST(user_id AS BIGINT),CAST(expires_at AS BIGINT) FROM logins",
    )
    .fetch_all(&source)
    .await?
    {
        sqlx::query("INSERT INTO logins(token_hash,user_id,expires_at) VALUES($1,$2,$3)")
            .bind(row.try_get::<String, _>(0)?)
            .bind(row.try_get::<i64, _>(1)?)
            .bind(row.try_get::<i64, _>(2)?)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("SELECT setval(pg_get_serial_sequence('users','id'),COALESCE(MAX(id),1),COUNT(*)>0) FROM users")
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
