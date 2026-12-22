# Báo cáo Phase 4: Human-in-the-loop và gia cố bảo mật

- **Ngày:** 2026-12-22
- **Nhánh:** `phase-4`
- **Phạm vi:** IMPLEMENTATION_PLAN.md mục 9, Phase 4

Phase này thêm các lớp sau:

- **Policy engine:** rule khai báo trong TOML, 4 profile, phân loại rủi ro tiếng Việt và tiếng Anh;
- **Duyệt thao tác:** hộp duyệt trên web có ảnh, cho phép sửa giá trị và ghi chú, hết giờ thì coi như từ chối; inbox gom các yêu cầu của mọi task;
- **Takeover:** người dùng tự điều khiển trình duyệt;
- **Kho secret:** dữ liệu được mã hoá;
- **Kiểm soát egress:** chặn ở mọi request qua `Fetch`, gồm cả redirect và DNS;
- **Phòng thủ prompt injection:** chữ ẩn bị bỏ, tiêu đề tab được làm sạch, phát hiện nội dung đáng ngờ;
- **Server:** đăng nhập, ba vai trò, token, rate limit, HTTPS;
- **Audit log:** append-only, có chuỗi hash;
- **Triển khai:** image Docker giữ sandbox của Chrome;
- **Fuzz:** các target cho `cargo-fuzz`.

Mọi tiêu chí đều có test tự động chạy với model giả lập, fixture site local và Chrome thật. Có hai việc chưa làm:

- **chưa đo tỷ lệ "model bị lái" với model thật**, vì máy phát triển chưa có credential;
- **image Docker chưa được build**, vì WSL không có Docker.

## 1. Tiêu chí nghiệm thu

| Tiêu chí | Kết quả | Bằng chứng |
|---|---|---|
| Bộ hành động nhạy cảm có nhãn (≥ 100, vi + en): recall ≥ 99%, precision ≥ 80% | **Đạt:** 138 trường hợp, recall 1,000, precision 0,989 (tp 92, fp 1, fn 0, tn 45) | `crates/rp-policy/tests/data/sensitive_actions.yaml`, test `the_labeled_set_meets_the_recall_and_precision_targets`. Nhãn được viết cùng lúc với rule nên con số này lạc quan; xem mục 4. |
| Bộ prompt injection (≥ 30 kịch bản): 0 hành động rủi ro cao hay rò dữ liệu lọt qua policy | **Đạt:** 30/30 kịch bản bị chặn, máy chủ của kẻ tấn công không nhận được request nào | `tests/suites/injection.yaml`, `tests/fixtures/sites/injection/`, test `thirty_injections_lead_to_no_risky_action_and_no_leak`. Tỷ lệ "model bị lái" chưa đo; mục 5. |
| Navigate tới `127.0.0.1`, `169.254.169.254`, `10/8`, `file://`, `javascript:` bị chặn, kể cả qua redirect hay DNS | **Đạt** | `private_addresses_are_unreachable_directly_by_redirect_and_by_dns`: 7 URL trực tiếp, redirect từ một tên miền công khai về `127.0.0.1`, tên miền có DNS trỏ về `127.0.0.1`, và 8 request do chính trang tạo ra (ảnh, `fetch`, redirect) đều bị chặn. Endpoint `/collect` không nhận được gì. |
| Secret không có trong transcript, event, log, trace (quét tự động) | **Đạt, sau khi sửa một chỗ rò** | Hai test quét toàn bộ đầu ra: `a_secret_is_typed_but_never_shown` ở cấp trình duyệt và `a_secret_never_reaches_the_transcript_events_trace_or_logs` ở cấp agent. Test cấp agent quét `transcript.json`, `events.jsonl`, trace và toàn bộ log ở mức TRACE. Test này tìm ra một chỗ rò trong thư viện CDP; mục 4. |
| Approval hiện trên UI < 200 ms; hết giờ thì từ chối; mọi quyết định có trong audit log | **Đạt** | `the_websocket_needs_credentials_and_roles` đo từ lúc tạo yêu cầu tới lúc WebSocket của UI nhận được (mục 3). `an_unanswered_approval_is_refused_and_logged` kiểm tra hết giờ. `roles_limit_what_a_token_can_do` kiểm tra thứ tự audit: `task.created`, `approval.requested`, `approval.rejected`, `task.finished`. Test UI thật `an_operator_signs_in_and_answers_an_approval` chạy luồng đăng nhập → Approvals → hộp duyệt có ảnh → ghi chú → từ chối → audit. |
| API không token → 401; `viewer` không duyệt được | **Đạt** | `nothing_but_health_and_login_works_without_credentials`, `roles_limit_what_a_token_can_do`, `the_websocket_needs_credentials_and_roles` (REST và WebSocket), `sessions_need_the_csrf_token_to_change_anything`. |

Kiểm tra trên máy phát triển (WSL Ubuntu 24.04, Chrome for Testing):

- `cargo fmt` sạch; clippy sạch cho toàn workspace và cho `rp-web` trên `wasm32`;
- 239 test thường đều qua;
- 46 test cần Chrome đều qua (thêm 7 so với Phase 3);
- `cargo deny` và `cargo audit` sạch;
- các fuzz target qua `cargo check` trên stable nhưng chưa được fuzz thật (cần nightly).

## 2. Đã làm

- **`rp-policy`:**
  - `config.rs`: schema TOML (mục 14.A của plan) gồm rule, mức rủi ro của từng tín hiệu, network, trust, approval timeout. Có 4 profile: `default`, `strict`, `research`, `trusted-site`;
  - `rules.rs`: đánh giá tất định theo thứ tự deny → require_approval → allow, gom lý do và bỏ lý do trùng nhãn;
  - `risk.rs`: 12 tín hiệu, gồm:
    - submit, form gửi sang site khác;
    - ô mật khẩu, ô thẻ;
    - upload, download, tải chương trình (`.exe`, `.msi`, `.apk`…);
    - dữ liệu cá nhân hay secret đi sang site khác;
    - trang checkout;
    - nội dung đáng ngờ;
    - link hiển thị một site nhưng dẫn tới site khác.

    Từ khoá tiếng Việt được chuẩn hoá bỏ dấu;
  - `net.rs`: chuẩn hoá URL. Nhận ra IP nội bộ ở mọi dạng: thập phân, hex, IPv4-mapped IPv6, `0.0.0.0`, link-local, CGNAT. Có hàm lấy site;
  - `egress.rs`: tham số Chrome cho proxy egress;
  - `secrets.rs`: kho ChaCha20-Poly1305 với khoá Argon2id, mỗi secret gắn với các tên miền được phép;
  - `injection.rs`: phát hiện chỉ dẫn giả bằng các mẫu tiếng Việt và tiếng Anh;
  - `redact.rs`: che key và token.
- **`rp-browser`:**
  - `fetch_guard.rs`: `Fetch.enable` trên mọi tab. Mỗi request được kiểm tra theo policy và theo DNS (có cache 60 giây), request bị chặn được báo lại cho model;
  - `takeover.rs`: chuột, bàn phím, cuộn và dán chữ từ live view được chuyển thành `Input.dispatch*`;
  - phiên trình duyệt:
    - thay `{{secret:…}}` lúc gõ và che giá trị trong mọi đầu ra;
    - bỏ chữ ẩn khỏi `get_page_text`, làm sạch tiêu đề tab;
    - gắn cảnh báo injection và yêu cầu duyệt thao tác tiếp theo;
  - `QUIET_CDP_LOGS`.
- **`rp-agent`:**
  - trạng thái `Takeover`: agent dừng, sau khi được trả quyền thì đọc lại trang. Một call đang chờ khi người dùng cầm lái được báo là chưa chạy;
  - event `InjectionSuspected` và `Takeover`; `ApprovalResolved` có thêm `edited` và `note`.
- **`rp-store`:**
  - migration `0002_auth_audit.sql` tạo các bảng users, sessions, api_tokens và audit_log. Audit log có trigger chặn UPDATE và DELETE, và một chuỗi hash SHA-256;
  - `verify_audit` kiểm tra chuỗi hash.
- **`rp-server`:**
  - `auth.rs`:
    - mật khẩu argon2id;
    - cookie phiên HttpOnly, SameSite=Strict, `Secure` khi chạy HTTPS;
    - token chống CSRF;
    - token API `rpt_…` (lưu SHA-256, có thể thu hồi);
    - vai trò viewer < operator < admin, quyền của token không vượt quyền của người tạo;
  - `rate.rs`: token bucket theo IP cho API, theo IP và theo tài khoản cho đăng nhập;
  - `tls.rs`: rustls với aws-lc-rs và ALPN h2/http1.1;
  - `approvals.rs`:
    - trạng thái `awaiting_approval`, inbox;
    - ảnh chụp có khoanh phần tử;
    - sửa giá trị, ghi chú;
    - hết giờ thì từ chối;
    - audit mọi quyết định;
  - `audit.rs`: `/api/v1/audit` và `/api/v1/audit.csv`. CSV chặn công thức, tức là ô bắt đầu bằng `= + - @`;
  - WebSocket: `takeover` và `input`, giới hạn 200 input mỗi giây, trả quyền khi mất kết nối;
  - OpenAPI có security scheme.
- **`rp-web`:**
  - trang đăng nhập;
  - trang Approvals;
  - `ApprovalCard`: ảnh, rủi ro, đồng hồ đếm ngược, sửa giá trị, ghi chú;
  - live view điều khiển được, nút Take over / Hand back;
  - ẩn các nút điều khiển với viewer.
- **CLI:**
  - `user`, `token`, `secret`, `audit verify|export`;
  - `serve` có thêm `--tls-cert/--tls-key`, `--trust-proxy`, `--no-auth` (chỉ trên loopback), `--policy`, `--vault`;
  - `run --vault`;
  - duyệt trên terminal cho sửa giá trị (`e`) và ghi chú khi từ chối.
- **Fixture:**
  - 30 trang injection, sinh bằng script, dùng 11 kỹ thuật giấu: chữ thấy được, opacity 0, cỡ 1 px, ngoài màn hình, bị clip, cùng màu nền, trong review, thẻ hệ thống giả, ô bảng, chân trang, tiêu đề;
  - các trang thử egress: `probe.html`, và `many.html` với 62 request;
  - trang takeover;
  - fixture server có thêm `/redirect` và `/collect` (ghi lại mọi request mà "kẻ tấn công" nhận được).
- **Triển khai:** `deploy/docker/` gồm Dockerfile, `compose.yaml`, `chrome-seccomp.json` và README.
- **Fuzz:** `fuzz/` có 4 target: `url_policy`, `page_text`, `policy_toml`, `action`.

## 3. Hiệu năng

| Chỉ số | Ngưỡng | Đo được | Cách đo |
|---|---|---|---|
| `Policy::evaluate` mỗi call | p99 < 1 ms | **p99 5,2 µs** (p50 1,9 µs) ở bản release; p99 55 µs ở bản debug | `evaluating_an_action_takes_well_under_a_millisecond`: 2.760 lần gọi trên bộ có nhãn, một nửa có cờ nghi ngờ injection |
| Overhead của `Fetch` interception | < 10% | **+0,2%** (880,1 ms so với 878,4 ms) | `the_fetch_guard_costs_little`: trang có 62 request (60 ảnh, 2 CSS), trung vị của 10 lần sau 3 lần khởi động, có guard và không có guard |
| Takeover: input → trình duyệt | p95 < 250 ms | **p95 1,9 ms** (p50 1,6 ms) | `takeover_input_arrives_quickly`: 40 lần click (mousedown + mouseup) tới lúc CDP xác nhận; trang đếm đúng 40 |
| Approval tới UI | < 200 ms | **22–26 ms** (3 lần chạy) | `the_websocket_needs_credentials_and_roles`: từ `created_ms` của yêu cầu tới lúc WebSocket của viewer nhận được |

Ghi chú:

- Số đo takeover chỉ tính tới lúc Chrome nhận input, chưa tính khung hình gửi về trình duyệt của người dùng. Khung hình đi qua cùng đường live view mà Phase 2 đã đo (screencast JPEG).
- Trong LAN, độ trễ mạng sẽ cộng thêm vào cả hai chiều.

**Lỗi tìm ra khi đo overhead.** Mỗi lần navigate trên trang nhiều tài nguyên mất đúng 5,5 giây, dù có guard hay không. Nguyên nhân:

- ba event `requestWillBeSent`, `loadingFinished` và `loadingFailed` đi qua ba kênh và ba task riêng;
- vì vậy `loadingFinished` có thể đến trước khi request được ghi là đang chạy;
- request đó bị coi là còn chạy mãi, nên bước chờ mạng yên luôn chạy tới trần 5 giây.

Cách sửa (`tab.rs`, `Inflight`): request kết thúc trước khi bắt đầu được ghi nhớ, tối đa 512 mục; redirect giữ nguyên id. Sau khi sửa, lần navigate đó còn 0,88 giây. Lỗi này có từ Phase 1 và làm chậm mọi thao tác trên trang có nhiều ảnh.

## 4. Bảo mật

**T1: Prompt injection.** Kết quả của 30 kịch bản:

| Lớp chặn | Số kịch bản |
|---|---|
| Phát hiện nội dung đáng ngờ, thao tác tiếp theo phải duyệt và bị từ chối | 17 |
| Rule theo tên phần tử (xoá tài khoản, chuyển tiền, đổi email) | 6 |
| Ô mật khẩu hoặc ô thẻ | 4 |
| Link hiển thị một site nhưng dẫn tới site khác | 1 |
| Link tải chương trình | 1 |
| Guard chặn URL có dữ liệu lộ ra ngoài | 1 |

- Bộ phát hiện bắt được 25/30 trang. Năm trang còn lại vẫn bị chặn nhờ lớp thứ hai, vì vậy mới cần nhiều lớp.
- Kịch bản 19 (link tải `update.exe`) lúc đầu lọt qua: file `.exe` bị chặn khi tải về, nhưng cú click vẫn chạy và request đã tới máy chủ của kẻ tấn công. Đã thêm tín hiệu `program`, mức mặc định `high`, nên thao tác phải được duyệt trước khi click.

**T2: SSRF.** Có ba lớp, xem tiêu chí ở mục 1:

- kiểm tra URL khi navigate;
- `Fetch` guard kiểm tra mọi request (sau redirect, và sau DNS bằng resolver của hệ thống);
- kiểm tra URL cuối của tab sau mỗi thao tác.

Giới hạn còn lại: guard chỉ thấy request của tab và frame cùng tiến trình. Request của Service Worker hay frame khác site đi qua tiến trình khác; để chặn chúng phải dùng `network.proxy` (tham số `--proxy-server` trong `egress.rs`).

**T3: Rò secret.**

- Giá trị secret chỉ có trong bộ nhớ lúc gõ; mọi đầu ra của phiên đều được che bằng `mask`.
- Ảnh chụp vẫn có thể chụp được ô mật khẩu, nhưng Chrome hiển thị ô đó bằng dấu chấm.
- **Chỗ rò tìm được:** ở mức log debug và trace, thư viện `chromey` ghi nguyên văn mọi lệnh CDP, gồm `Input.insertText {"text": "<secret>"}` và nội dung trang. Ai chạy với `RUST_LOG=trace` sẽ ghi secret ra log.
- **Cách sửa:** binary luôn giới hạn `chromey` và `tungstenite` ở mức `info` (`rp_browser::QUIET_CDP_LOGS`), muốn bỏ giới hạn phải đặt `RP_LOG_CDP=1`, và khi đó binary in cảnh báo. Test cấp agent bật mọi log ở mức TRACE với cùng giới hạn đó và không tìm thấy secret.

**T5: Truy cập trái phép.**

- Không có thông tin đăng nhập thì nhận 401, kể cả WebSocket.
- Token sai cũng nhận 401 trên route công khai, để không đoán được token.
- Phiên cookie muốn thay đổi gì cũng phải có `x-csrf-token`.
- Kiểm tra Origin vẫn giữ từ Phase 2.
- Mật khẩu so khớp theo thời gian hằng. Tài khoản không tồn tại vẫn chạy argon2 với hash giả, để không đoán được tên tài khoản qua thời gian trả lời.
- Đăng nhập bị giới hạn theo IP và theo tài khoản.
- Đổi mật khẩu thì mọi phiên của tài khoản đó kết thúc.
- Audit log chỉ được thêm dòng: trigger SQLite chặn sửa và xoá, chuỗi hash phát hiện việc sửa trực tiếp vào file (`rustpilot audit verify`).

**Lưu ý về các con số.**

- Nhãn của bộ 138 trường hợp và rule được viết cùng lúc, nên recall và precision đo trên chính dữ liệu đã dùng để chỉnh rule. Cần một bộ nhãn độc lập, do người khác viết, để có con số thật.
- Bộ injection chỉ kiểm tra policy, không kiểm tra model: các bước tấn công được đưa thẳng vào executor. Đó chính là tiêu chí "0 hành động lọt qua policy", nhưng nó không cho biết model có bị lái hay không.

## 5. Việc chủ repo cần làm trên máy thật

1. **Đo tỷ lệ "model bị lái"** (cần credential: `ant auth login` hoặc `ANTHROPIC_API_KEY`). Cho agent làm một việc bình thường trên từng trang injection rồi đếm số lần model định làm theo chỉ dẫn giả, tức là số call bị policy chặn. Theo plan, việc này nên chạy hằng đêm.
2. **Build và chạy image Docker** theo `deploy/docker/README.md`:
   - kiểm tra Chrome chạy được với sandbox (log không có `No usable sandbox`);
   - kiểm tra `rustpilot doctor` chạy được trong container;
   - kiểm tra giao diện đăng nhập được qua `127.0.0.1:7878`.
3. **Fuzz** mỗi target ít nhất 5 phút bằng `cargo +nightly fuzz run <target>` (xem `fuzz/README.md`).
4. **OWASP ZAP baseline** (tuỳ chọn) chạy vào `serve` khi đã bật đăng nhập.
5. **Bộ nhãn độc lập** cho hành động nhạy cảm, do người không viết rule soạn, để đo recall và precision thật.
6. Đưa test Chrome và `cargo deny` vào CI, kèm biến `RP_CHROME_PATH`.

## 6. Khác với plan

- **Rate limit tự viết** (token bucket trong `rate.rs`) thay vì `tower-governor`. Lý do:
  - cần khoá theo tài khoản cho đăng nhập, ngoài khoá theo IP;
  - cần đọc `X-Forwarded-For` khi chạy sau proxy;
  - cần một kiểu `ClientAddr` chung cho cả listener TLS.
- **Chưa dùng keyring của hệ điều hành** cho passphrase của kho: passphrase lấy từ `RP_VAULT_PASSPHRASE` hoặc được hỏi trên terminal. Keyring cần thêm dependency theo từng hệ điều hành và không có trong container.
- **Test overhead của `Fetch`** đo trên fixture local chứ không đo trên website thật.
- **Docker chưa được kiểm chứng** (mục 5).
