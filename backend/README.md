# GrowSafe backend Rust

Từ thư mục gốc repo, mở PowerShell và chạy server với SQLite, bộ nhớ phiên và câu mẫu.

```powershell
$env:MODEL_PROVIDER = "fake"
cargo +1.95.0 run --locked --manifest-path backend/Cargo.toml -- serve
```

Frontend hiện tại dùng `http://127.0.0.1:6161`. Khi dùng OpenRouter, đặt `MODEL_PROVIDER=openrouter`, `MODEL_NAME` và `API_KEY` trong cấu hình môi trường. Bật `GROWSAFE_SHOW_DRAFT_SCENES=1` để thử màn nháp trên máy local. TTS cần `ffmpeg` trong PATH và khoá OpenRouter.

CLI Rust hỗ trợ `check`, `chat`, `eval`, `score`, `simulate` và `migrate-sqlite`. Thêm `--help` sau mỗi lệnh để xem tham số. Các lệnh ghi kết quả tạo file mới.

```powershell
cargo +1.95.0 test --locked --manifest-path backend/Cargo.toml
cargo +1.95.0 run --locked --manifest-path backend/Cargo.toml -- check
cargo +1.95.0 run --locked --manifest-path backend/Cargo.toml -- eval --try
```

Dùng cấu hình Compose hiện có để chạy thử Rust trong môi trường tách biệt.

```bash
GROWSAFE_BACKEND=rust infra/scripts/compose.sh up -d --build
```

Rust đọc cùng schema tài khoản và tiến độ. Redis dùng namespace riêng cho phiên đang chơi, vì vậy chuyển backend sẽ yêu cầu mở phiên mới. Dùng PostgreSQL và Redis khi chạy nhiều replica. Khởi động lại Compose với `GROWSAFE_BACKEND=python` để quay về image Python.

## Trạng thái kiểm chứng

Test trên Windows chạy server thật với SQLite và gửi request qua HTTP cho cả hai nhóm tuổi. Test model dùng một endpoint giả theo giao thức OpenAI để chạy vòng tool qua ADK và LiteLLM. CLI đã đọc 24 câu benchmark, ghi kết quả chế độ fake, chạy 10 phiên mô phỏng và đọc lại điểm lịch sử.

Việc chọn backend Rust trong Compose là chủ động để có thể thử riêng trước khi chuyển traffic. Cần chạy lại trên staging với PostgreSQL, Redis và OpenRouter, kiểm tra âm thanh MP3 từ provider, so sánh chất lượng AI và đo p95/RAM dưới cùng tải. Kết quả chế độ fake chỉ xác nhận luồng chạy và định dạng dữ liệu.

Chi tiết phạm vi và mốc triển khai ở [kế hoạch migration](../docs/rust-migration-plan.md).
