# Kế hoạch chuyển backend GrowSafe sang Rust

Trạng thái: bản kế hoạch cập nhật trên nhánh `develop-rust` (03/12/2026). Mục tiêu là thay **toàn bộ backend phục vụ sản phẩm** trong `codebase/` bằng Rust, gồm API, agent, model, guardrail, game, Góc Tò Mò, auth, lưu trữ, TTS, trace và công cụ đánh giá/chạy mô phỏng. Giữ giao diện Next.js và kho nội dung JSON. Các run Python cũ là hồ sơ lịch sử, không phải runtime của backend mới. Hợp đồng HTTP với `frontend/lib/api.ts` được giữ trong quá trình chuyển.

## Phạm vi hiện tại

| Miền | Python hiện tại | Cần chuyển |
|---|---|---|
| HTTP, điều phối, trace | `server.py`, `prod_trace.py`, `tracing.py` | Route, lỗi HTTP, CORS, request ID, usage và log |
| Game và an toàn | `game.py`, `agent.py`, `guardrails.py`, `tools.py`, `lines.py` | Luật màn, chấm, phản hồi, pre/postcheck, bản nháp |
| Góc Tò Mò | `ask.py` | Phân loại, giới hạn chủ đề/tuổi, phiên hỏi đáp và báo cáo |
| Tài khoản | `auth.py`, `migrate_sqlite.py` | Đăng ký, đăng nhập, token, tiến độ, giới hạn lượt |
| Trạng thái phiên | `store.py` | Redis hoặc RAM, TTL, khoá theo phiên, ràng buộc chủ sở hữu |
| Model và giọng nói | `ai.py`, `tts.py` | OpenRouter, usage token, timeout, TTS, cache và MP3 |
| Đánh giá và mô phỏng | `run.py`, `eval/run_eval.py`, `cost/simulate.py` | CLI Rust cho smoke test, eval, score và simulate; giữ nguyên hồ sơ run cũ |
| Triển khai | `infra/Dockerfile.api`, Compose, Nginx | Build Rust, healthcheck, cấu hình và rollback |

Nguồn hợp đồng bên ngoài: `frontend/lib/api.ts`, `frontend/lib/types.ts`, `data/*.json` và schema tài khoản hiện tại. Có 18 tình huống (11 đã duyệt, 7 bản nháp), 12 quy tắc, 12 chủ đề hỏi đáp. Production phải tiếp tục ẩn màn nháp.

## Nguyên tắc chuyển đổi

1. **Tương thích trước, tối ưu sau.** Giữ URL, method, JSON field, HTTP status, Bearer token, định dạng MP3 và ngữ nghĩa lỗi đủ để frontend cũ chạy được. Ghi rõ những thay đổi có chủ đích vào bảng hợp đồng trước khi sửa frontend.
2. **An toàn không suy giảm.** Nút `/api/help` trả ngay cả khi model, Redis hoặc DB lỗi. Precheck và che PII chạy trước khi gọi model; postcheck chạy trước khi trả lời hoặc đưa vào TTS. Không gửi báo cáo tự động.
3. **Một backend ở thời điểm phục vụ.** Rust chạy song song Python ở môi trường thử nghiệm; Nginx đổi upstream sau khi qua các cổng kiểm tra. Có đường quay lại Python trong lần triển khai đầu.
4. **Giữ dữ liệu tài khoản.** Rust đọc được schema PostgreSQL/SQLite, hash scrypt và token hiện tại; không buộc người dùng đăng ký lại. Phiên Redis có TTL ngắn nên có thể chờ hết hạn hoặc viết bộ đọc tương thích trong lúc chuyển.
5. **Đo bằng cùng tải.** Chỉ kết luận Rust nhanh/rẻ hơn khi đo cùng request, model, dữ liệu và mức đồng thời. Chi phí token do model trả về, không ước lượng.

## Thư viện và trách nhiệm

| Thành phần Python | Thư viện Rust định dùng | Phần ứng dụng tự viết / điểm phải kiểm chứng |
|---|---|---|
| Google ADK (`agent.py`) | [`adk-rust`](https://docs.rs/crate/adk-rust/3.0.0) | Các vai Giám khảo, Tin, Gợi ý, Đạo diễn, báo cáo; tool, runner, callback, giới hạn bước. Chỉ bật feature cần dùng, tránh preset lớn không phục vụ game. |
| LiteLLM (`ai.py`) | [`litellm-rust`](https://docs.rs/crate/litellm-rust/0.5.4) | Một `ModelGateway` dùng chung cho các vai, định tuyến OpenRouter, chuẩn hoá usage và lỗi. Viết adapter triển khai `adk_core::Llm` trên `litellm-rust`; đây là việc phải chứng minh bằng code, không giả định hai crate tích hợp sẵn. |
| FastAPI / Pydantic | [Axum](https://docs.rs/axum/latest/axum/) + Tokio + Serde | Route và DTO tương thích JSON/status hiện tại; kiểm tra input tại biên API. |
| SQLite / psycopg | [SQLx](https://docs.rs/sqlx/latest/sqlx/) | Truy vấn và migration tương thích schema cũ, transaction, pool; hỗ trợ cả PostgreSQL production và SQLite local. |
| Redis Python / RAM | [redis-rs](https://docs.rs/redis/latest/redis/) + store RAM nội bộ | TTL, khoá phiên, rate limit nguyên tử và chủ sở hữu phiên. |
| `hashlib.scrypt`, `secrets` | [scrypt](https://docs.rs/scrypt/latest/scrypt/) + `sha2`, RNG hệ điều hành, so sánh hằng thời gian | Giữ đúng thông số cũ `N=2^14, r=8, p=1, dkLen=32`, salt và token để tài khoản cũ đăng nhập được. Không dùng mặc định mới của crate để xác minh hash cũ. |
| `prod_trace.py`, `tracing.py` | `tracing`, `tracing-subscriber`, OpenTelemetry khi cần xuất metric/trace | Request ID, model/tool call, token thật; lọc lời trẻ và PII khỏi log. |
| CORS, timeout, lỗi HTTP | `tower-http` và Tokio | Whitelist origin, timeout request/model, response lỗi đúng frontend. |
| TTS HTTP và WAV→MP3 | `reqwest` cho endpoint TTS; `ffmpeg` subprocess ở bản đầu | Kiểm tra lời được phép đọc, cache, role, audio/mpeg. `litellm-rust` hiện tài liệu tập trung chat/embedding/image/video nên không mặc định dùng cho TTS. |

`adk-rust` 3.0.0 có agent, tool, session, callback và model abstraction. `litellm-rust` 0.5.4 có chat, tool calls và định tuyến provider nhưng dự án tự ghi API còn thay đổi; vì vậy khoá phiên bản trong `Cargo.lock` và đặt bước adapter ở đầu. ADK-Rust cũng có client OpenRouter gốc; kế hoạch này **vẫn dùng `litellm-rust` cho mọi lời gọi chat của sản phẩm** theo yêu cầu, không vô tình thay bằng client đó. Nếu adapter thiếu một năng lực bắt buộc, ghi kết quả và điều chỉnh cách tích hợp trước khi chuyển logic game.

Một workspace Rust gồm `api`, `domain`, `agents`, `model_gateway`, `storage`, `content`, `tts` và `cli` (có thể bắt đầu là module, tách crate khi ranh giới rõ). `domain` chứa luật thuần và guardrail; `agents` khai báo các vai ADK và tool; `model_gateway` là adapter duy nhất tới `litellm-rust`. Không để handler HTTP gọi model trực tiếp. Session game ở Redis/RAM; session ADK ngắn hạn cho mỗi lượt để ngữ cảnh không tăng vô hạn.

## Các giai đoạn và điều kiện hoàn tất

### 0. Chốt mốc hành vi

- Xuất bảng tất cả endpoint từ `server.py` và `auth.py`: request/response mẫu, status, auth, timeout, tác động lưu trữ.
- Chụp bộ mẫu JSON từ Python ở chế độ fake cho game, Góc Tò Mò, auth, help, lỗi; che mọi dữ liệu cá nhân. Tạo bộ kiểm thử hợp đồng chạy được trên cả hai server.
- Ghi schema DB, Redis key/TTL và quy tắc tiến độ. Tách câu thử AI thành kiểm tra an toàn bắt buộc và kiểm tra chất lượng có dao động.
- Đo mốc p50/p95, RAM, lỗi và token trên một tải thử cố định. Không lấy báo cáo chi phí cũ làm số đo của luồng hiện nay.

**Qua cổng:** hợp đồng API và cách so sánh được lưu trong repo; có thể phát hiện khác biệt Python/Rust tự động.

### 1. Kiểm chứng stack AI và dựng nền Rust

- Dựng workspace, khoá phiên bản và feature của `adk-rust`/`litellm-rust`; build trên Windows và Linux.
- Viết một adapter `adk_core::Llm` qua `litellm-rust`. Chạy một agent ADK gọi một tool đọc dữ liệu, trả kết quả rồi ghi token từ `usage`; kiểm tra timeout, huỷ request, lỗi provider, thứ tự message, nội dung reasoning không lọt ra output. Đây là cổng kỹ thuật bắt buộc trước khi port `agent.py`.
- Cấu hình, đọc `data/*.json`, logging, `/health`, xử lý lỗi, Docker build và lệnh chạy local.
- Chuyển `POST /api/help` và nội dung fallback ngoại tuyến trước; không phụ thuộc DB/model.
- Dùng cùng mẫu JSON của Python để kiểm tra parse, lọc màn `duyet: false`, trần tuổi và thông điệp trợ giúp.

**Qua cổng:** adapter ADK ↔ LiteLLM chạy tool call và lấy usage thật; build trên Windows/Linux; help và health đúng hợp đồng kể cả khi các dịch vụ ngoài không hoạt động.

### 2. Chuyển tài khoản và lưu trữ

- Auth, scrypt, token, progress và rate limit; giữ tương thích DB hiện có.
- Redis/RAM, TTL 45 phút, khoá theo phiên, kiểm tra chủ sở hữu phiên và xử lý request trùng/đồng thời.
- Kiểm thử đăng nhập bằng tài khoản thử tạo ở Python, đọc tiến độ trong Rust và ngược lại; không dùng tài khoản người thật trong fixture.

**Qua cổng:** frontend đăng nhập, đồng bộ tiến độ và tiếp tục phiên qua nhiều replica Rust; không lộ phiên giữa hai tài khoản.

### 3. Chuyển lõi game và guardrail

- Logic mở màn, bậc, hội thoại kịch bản, thám tử, thẻ, gợi ý, báo cáo cuối phiên.
- Precheck, PII mask, postcheck và fallback theo dữ liệu `lines.json`; ưu tiên kiểm tra các câu nghi xâm hại thật, injection và từ ngữ đổ lỗi.
- So sánh response và chuyển trạng thái qua các hành trình hoàn chỉnh ở hai nhóm tuổi, gồm trường hợp trả lời lại, hết màn, dừng cần giúp.

**Qua cổng:** cùng dữ liệu đầu vào cho kết quả luật và chuyển trạng thái tương đương Python; các kiểm tra an toàn bắt buộc đều qua.

### 4. Chuyển toàn bộ vai AI và Góc Tò Mò

- Dùng `adk-rust` cho vai Tin và các vai AI phù hợp; `litellm-rust` qua `ModelGateway` cho mọi lần gọi chat, gồm Giám khảo trả JSON được xác thực, gợi ý, đạo diễn, báo cáo và phân loại/hỏi đáp. Giữ timeout, retry có giới hạn và usage thực.
- Tool ADK chỉ truy cập dữ liệu đã khai báo; giới hạn số lời gọi model/tool và cô lập session mỗi lượt. Không để nội dung trẻ tự đổi luật hay gọi công cụ ghi ngoài phạm vi.
- Chạy lại 24 câu thử gốc và bộ `eval/extra/hoi-tin.csv` với model thật. Chấm tay câu an toàn và ghi run mới, không sửa các run cũ. So sánh chất lượng nhiều lượt vì output model dao động.

**Qua cổng:** đạt chuẩn an toàn hiện có; không có hồi quy nghiêm trọng ở câu trả lời và báo cáo; token được ghi từ `usage`.

### 5. TTS, CLI đánh giá, hiệu năng và triển khai

- `/api/tts` chỉ đọc lời server đã tạo trong đúng phiên, giữ `audio/mpeg`, giới hạn role, cache và fallback phía frontend.
- Viết CLI Rust thay các lệnh vận hành backend (`serve`, `check`, `eval`, `score`, `simulate`) và trace/run mới, đọc bộ câu thử hiện có mà không sửa hồ sơ run Python cũ.
- Chạy load test với Redis/PostgreSQL, đo p50/p95, RAM, lỗi, token và chi phí; tối ưu phần chậm thực sự (số lần gọi model, dữ liệu gửi vào, contention, cache).
- Đổi Nginx upstream sang Rust, theo dõi lỗi và độ trễ; giữ image Python để rollback lần đầu. Sau thời gian ổn định, bỏ Python khỏi image production và cập nhật tài liệu chạy/deploy.

**Qua cổng:** frontend cũ chạy trọn hành trình, CLI Rust chạy đủ kiểm chứng và mô phỏng, kết quả an toàn đạt, số đo dưới tải được lưu, restart replica không mất phiên, rollback đã thử. Image production không còn Python, Google ADK Python hay LiteLLM Python.

## Việc đầu tiên trên nhánh này

Tạo bảng hợp đồng endpoint và fixture ở giai đoạn 0. Ngay sau đó làm proof of concept `adk-rust` + `litellm-rust` với một tool, usage và timeout; đây là rủi ro tích hợp lớn nhất. Khi qua cổng đó, dựng Rust service tối thiểu với `/health` và `/api/help`.

Lượt triển khai đầu đã có tại [backend/](../backend/README.md), gồm server, lưu trữ, AI, TTS và CLI. Test qua HTTP với SQLite và test adapter với provider mô phỏng đã chạy trên Windows. Compose có tuỳ chọn chọn image Rust để kiểm tra staging. Các cổng liên quan đến OpenRouter thật, PostgreSQL, Redis nhiều replica, tải và rollback production vẫn cần kiểm chứng.

## Vấn đề cần xử lý song song

- `spec.md` hiện có dấu xung đột merge ở §9 và changelog; cần hòa giải tài liệu trước khi dùng làm nguồn chuẩn cho hợp đồng mới.
- Tài liệu chi phí hiện ghi số mô phỏng của luồng AI cũ; lập số đo mới trước khi tuyên bố tối ưu chi phí.
- Kế hoạch này chưa ấn định mục tiêu p95/RAM/chi phí. Dùng số đo giai đoạn 0 để chốt ngưỡng thực tế.
