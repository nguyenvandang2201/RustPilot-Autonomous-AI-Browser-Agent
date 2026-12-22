# Báo cáo Phase 2: Web UI, realtime và lịch sử

- **Ngày:** 2026-12-22
- **Nhánh:** `phase-2`
- **Phạm vi:** IMPLEMENTATION_PLAN.md mục 9, Phase 2

`rustpilot serve` mở giao diện web tại `http://127.0.0.1:7878`. Từ đó bạn tạo task, xem trình duyệt của agent chạy trực tiếp, theo dõi timeline từng bước, tạm dừng, tiếp tục, huỷ, và duyệt các hành động cần xác nhận. Lịch sử lưu trong SQLite nên vẫn còn sau khi khởi động lại server. Cả năm tiêu chí nghiệm thu đều có test tự động; các test này chạy với Chrome thật và model giả lập. Chưa chạy với model thật vì máy phát triển vẫn chưa có credential.

## 1. Tiêu chí nghiệm thu

| Tiêu chí | Kết quả | Bằng chứng |
|---|---|---|
| Tạo task từ UI, live view và timeline cập nhật realtime; pause/resume/cancel có tác dụng trong ≤ 1 bước | **Đạt** | `e2e_ui::the_ui_creates_follows_and_replays_tasks`: tạo task bằng form, thấy ảnh live từ Chrome thật, timeline cập nhật. Điều khiển được kiểm tra qua REST (`pause_resume_and_cancel_take_effect_within_a_step`) và qua WebSocket (`control_and_approvals_work_over_the_socket`). |
| Đóng tab UI rồi mở lại: timeline đầy đủ, không mất event (test tự động) | **Đạt** | Bước 3 của test E2E mở lại trang và thấy đủ 13 bước. `a_client_that_reconnects_from_its_last_seq_misses_nothing` kiểm tra việc kết nối lại; `a_slow_subscriber_is_told_it_lagged` kiểm tra client chậm. |
| Khởi động lại server: lịch sử cũ vẫn xem được, ảnh vẫn mở được | **Đạt** | `history_and_pictures_survive_a_restart` và bước 4 của test E2E. Task đang chạy dở khi server dừng đột ngột được đánh dấu `interrupted`. |
| Chạy song song 5 task, mỗi task có live view riêng | **Đạt qua API** | `five_tasks_run_at_once_in_one_chrome_each_with_its_own_live_view`: 5 task chạy cùng lúc trên một Chrome, mỗi task một BrowserContext, mỗi task nhận ảnh riêng qua WebSocket. Trong test, task được tạo qua API; UI dùng đúng đường WebSocket đó. Chưa thử bằng tay với 5 tab UI. |
| OpenAPI sinh tự động, truy cập được tại `/api/docs` | **Đạt** | `the_openapi_document_lists_every_route`. Tài liệu JSON ở `/api/openapi.json` sinh từ chú thích trên route (utoipa). `/api/docs` hiển thị bằng Scalar tải từ CDN, nên trang này cần internet; file JSON thì không. |

Kiểm tra trên máy phát triển (WSL Ubuntu 24.04):

- fmt sạch; clippy sạch cho toàn workspace và cho `rp-web` trên `wasm32`.
- 114 test thường và 28 test cần Chrome đều qua.
- `cargo deny` và `cargo audit` sạch.
- `cargo check` cho Windows (`x86_64-pc-windows-gnu`) sạch.

## 2. Đã làm

- **`rp-protocol`:**
  - kiểu dữ liệu dùng chung cho server và UI (task, bước, phê duyệt, tin nhắn WebSocket);
  - hàm `apply_event`, dựng timeline từng bước từ event; server và UI cùng dùng hàm này;
  - biên dịch được cho `wasm32`.
- **`rp-store`:**
  - SQLite ở chế độ WAL, migration `0001_init.sql`;
  - ghi event theo lô trong một transaction, mỗi lô cập nhật luôn bảng `steps` và số liệu tổng của task;
  - artifact lưu theo SHA-256 và ghi file nguyên tử;
  - phân trang bằng cursor, tìm kiếm theo prompt.
- **`rp-server`:**
  - REST `/api/v1` đúng bảng trong plan, thêm `GET /tasks/{id}/steps/{step}/screenshot` và các route phê duyệt;
  - WebSocket `/ws`: replay rồi phát live, báo `lagged` khi client chậm, gửi ảnh live dạng nhị phân, nhận lệnh điều khiển;
  - hub: mỗi task giữ một buffer event, tin nhắn chỉ serialize một lần cho mọi subscriber, ghi vào store theo lô;
  - supervisor: semaphore giới hạn N task, một Chrome dùng chung, mỗi task một BrowserContext;
  - OpenAPI; kiểm tra `Origin`; giới hạn kích thước body.
- **`rp-agent`:**
  - `TaskControl` cho pause/resume/cancel: agent kiểm tra trước mỗi bước, lệnh cancel ngắt ngang cả lượt gọi model đang chạy;
  - thời gian tạm dừng không bị tính vào ngân sách thời gian;
  - thêm event `Paused`/`Resumed`;
  - che mật khẩu và key ngay trong agent trước khi event đi tới bất kỳ đích nào. Trước đây chỉ trace trên đĩa được che; nay cơ sở dữ liệu của server cũng chỉ nhận bản đã che.
- **`rp-browser`:**
  - live view: `Page.startScreencast` (JPEG chất lượng 60, tối đa 1280×800, xác nhận từng frame) đi theo tab đang hoạt động;
  - khung đỏ đánh dấu phần tử sắp thao tác.
- **`rp-web`:** Leptos 0.8 CSR, build bằng `trunk`. Gồm bốn trang:
  - Dashboard: task đang chạy và vừa xong, cập nhật live;
  - New task;
  - Task: live view có khung đỏ, timeline, nút điều khiển, hộp phê duyệt, tua lại từng bước bằng ảnh đã lưu;
  - History: tìm kiếm, lọc, tải thêm.

  WebSocket tự kết nối lại và subscribe tiếp từ event cuối đã nhận.
- **CLI:**
  - `rustpilot serve`: mặc định bind localhost; bind ra ngoài phải thêm `--allow-remote`, kèm cảnh báo;
  - `doctor` dùng chung danh sách đường dẫn Chrome với agent.
- **CI:** thêm clippy cho `wasm32`; job browser build UI bằng `trunk` trước khi chạy test E2E.

## 3. Hiệu năng

| Chỉ số | Ngưỡng | Đo được | Cách đo |
|---|---|---|---|
| Độ trễ event, từ lúc phát ra tới lúc client nhận | p95 < 100 ms | p95 **19 ms**, p50 6 ms | 50 client WebSocket cùng theo một task, 10.600 event, bản debug, trình duyệt giả (`fifty_subscribers_get_events_within_100_ms`) |
| Screencast 1280×800 | ≥ 10 fps | **60 fps** | Trang có hoạt ảnh liên tục, Chrome for Testing chạy headless (`the_live_view_keeps_up_with_a_changing_page`) |
| CPU server cho mỗi luồng screencast | < 5% một core | **Chưa đo** | |
| REST | p95 < 30 ms ở 200 RPS | p95 **2,4 ms** ở 5.645 RPS | 2.000 lượt đọc, 8 luồng song song, gọi thẳng router không qua TCP, bản debug (`rest_reads_keep_p95_under_30_ms`). Chưa đo bằng `oha` qua mạng. |
| Ghi event SQLite | ≥ 2.000 event/s | **4.862 event/s** | Lô 500 event, bản debug (`batched_writes_are_fast`) |
| Replay 1.000 event khi kết nối lại | < 500 ms | **63 ms** | Qua WebSocket; riêng phần đọc store mất 11 ms |

Bản WebAssembly của UI nặng 3,3 MB. Bước `wasm-opt` đang tắt vì phải tải binaryen; với UI chạy ở localhost, kích thước này chấp nhận được.

## 4. Bảo mật

- Server chỉ nghe ở localhost. Muốn bind địa chỉ khác phải có `--allow-remote`, và server in cảnh báo vì Phase 2 chưa có đăng nhập.
- Request thay đổi dữ liệu và lệnh nâng cấp WebSocket từ origin khác bị từ chối (403). Có test.
- Không trả header CORS, nên trình duyệt chặn trang web khác đọc dữ liệu.
- Body tối đa 64 KB; prompt tối đa 20.000 ký tự. Policy profile chỉ nhận `default` và `test`, nên request không thể khiến server đọc một file tuỳ ý.
- Artifact chỉ lấy được theo ID (kiểm tra là chuỗi hex). `Content-Type` cố định:
  - ảnh hiển thị trực tiếp;
  - mọi loại khác trả về dạng `attachment`.
- Mọi phản hồi có các header:
  - `X-Content-Type-Options: nosniff`;
  - `X-Frame-Options: DENY`;
  - `Referrer-Policy: no-referrer`.
- UI hiển thị nội dung lấy từ trang dưới dạng text, không dùng `inner_html`.
- Mật khẩu và key bị che trước khi lưu. Tuy vậy ảnh chụp vẫn chứa nội dung trang, nên thư mục `rustpilot-data/` nằm trong `.gitignore`.
- **Chưa làm:**
  - Content-Security-Policy, vì trang `/api/docs` tải Scalar từ CDN và WebAssembly cần `wasm-unsafe-eval`;
  - đăng nhập (Phase 4).

## 5. Việc chủ repo cần làm trên máy thật

1. Build UI rồi chạy server:

   ```sh
   rustup target add wasm32-unknown-unknown
   cargo install trunk --locked
   (cd crates/rp-web && trunk build --release)
   ant auth login   # hoặc đặt ANTHROPIC_API_KEY
   cargo run --release -p rustpilot -- serve
   ```

   Sau đó mở `http://127.0.0.1:7878` và chạy một task thật, ví dụ trên books.toscrape.com.
2. Thử UI bằng Chrome, Edge và Firefox trên Windows, mở 5 tab cùng lúc. Tiêu chí 4 mới được kiểm tra qua API.
3. Mở `/api/docs` (cần internet).
4. Đo hai tỷ lệ thành công còn treo từ Phase 1 (lệnh ở mục 5 của `phase-1.md`).

## 6. Khác với thiết kế trong plan

| Plan | Đã làm | Lý do |
|---|---|---|
| Schema: cột `status`, thời gian dạng TEXT; bảng `steps` có các cột `thought`, `actions_json`, `outcome_json` | Cột `state`; thời gian là số mili giây kể từ epoch; `steps.view_json` chứa cả `StepView`; thêm `tasks.last_seq`, `tasks.steps`, `tasks.failure_json` | `StepView` là kiểu dùng chung với UI, lưu nguyên khối thì không phải ghép lại từ nhiều cột. Số mili giây so sánh và sắp xếp được mà không cần parse. Tham số lọc của API vẫn tên là `status` như plan. |
| Repository dạng trait | Một struct `Store` cụ thể | Hiện chỉ có SQLite. Trait sẽ thêm khi có Postgres (ADR-005). |
| Truy vấn sqlx | Kiểm tra lúc chạy (`sqlx::query`), không dùng macro kiểm tra lúc biên dịch | Build không cần `DATABASE_URL`. Mọi truy vấn đều có test chạy qua. |
| Tailwind | CSS thường (`crates/rp-web/style.css`) | Build không cần Node hay Tailwind CLI. |
| `wasm-bindgen-test` cho component | Test native cho phần logic hiển thị (`rp-web/src/view.rs`) và test E2E dùng `rp-browser` | Test E2E kiểm tra UI thật trong Chrome thật, bao luôn phần component. |
| `oha` cho REST | Test Rust gọi thẳng router | Chạy được trong CI mà không cần cài thêm công cụ. |
| Phê duyệt trên UI thuộc Phase 4 | Làm bản tối giản ngay | Server không có terminal để hỏi. Nếu không có UI phê duyệt, mọi hành động nhạy cảm sẽ bị từ chối. Chờ quá 5 phút thì coi như từ chối. |
| `routes/tasks.rs` | Một file `routes.rs` | API còn nhỏ. |

Ngoài plan:

- `FailureKind::Interrupted` cho task bị dừng do server khởi động lại.
- Fixture `lab/animation.html` để đo fps.
- `deny.toml` cho phép thêm hai license permissive mà Leptos kéo theo: BSL-1.0 (`xxhash-rust`) và CC0-1.0 (`base16`).
- `.cargo/audit.toml` bỏ qua RUSTSEC-2024-0436. Advisory này báo `paste` không còn được bảo trì, không phải lỗ hổng; Leptos phụ thuộc vào `paste`.

## 7. Còn lại và rủi ro

- Lệnh `navigate` của agent chờ trang "lắng" trước khi trả về. Với trang luôn giữ kết nối mở (chính UI này, có WebSocket stream ảnh), lệnh chờ tới hết thời hạn, mất vài giây. Test E2E đã tính đến điều này. Nên xem lại ở Phase 3.
- Leptos 0.9 đang ở bản RC. Khi nâng lên có thể phải sửa UI; mã UI hiện khoảng 1.700 dòng Rust.
- Chưa đo CPU của screencast, và chưa chạy server liên tục nhiều giờ.
