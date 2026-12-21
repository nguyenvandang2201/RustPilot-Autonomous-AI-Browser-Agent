# Báo cáo Phase 0: nền móng và spike kỹ thuật

- **Ngày:** 2026-12-21
- **Nhánh:** `phase-0`
- **Phạm vi:** IMPLEMENTATION_PLAN.md mục 9, Phase 0

## 1. Tiêu chí nghiệm thu

| Tiêu chí | Kết quả | Bằng chứng / còn thiếu |
|---|---|---|
| CI xanh trên nhánh chính; build sạch trên Linux và Windows | **Chưa xác nhận trên CI**, đạt khi chạy local | Workflow `.github/workflows/ci.yml` chưa chạy lần nào vì nhánh chưa push. Xem chi tiết bên dưới bảng. |
| Spike chạy được cả 6 năng lực CDP trên ≥ 8/10 site | **Đạt một phần** | Chi tiết bên dưới bảng. |
| Spike LLM hoàn thành một vòng tool call đúng định dạng (API không trả 400) | **Đạt với mock; chưa chạy với API thật** | Spike chạy 4 lượt có streaming qua SDK `anthropic` 0.3.0. Mọi request body khớp hợp đồng của `browser_toolset_20260801` (ADR-002). Phần "API không trả 400" cần credential: chủ repo chạy `ant auth login` rồi `cargo run -p spike-llm -- --live`. |
| Báo cáo baseline: capture AX/DOM (p50/p95), số node, token ước tính | **Đạt** | Mục 3 của báo cáo này. |
| 5 ADR được duyệt | **Đã viết, chờ duyệt** | `docs/adr/001` tới `005`, trạng thái "Đề xuất". |

**Chi tiết: CI và build.** Đã chạy local:

- **Linux** (WSL Ubuntu 24.04): `cargo fmt --check`, `cargo clippy --workspace --all-targets -D warnings`, `cargo nextest run` (13 test qua, 1 test cần Chrome cũng qua khi chạy với `--ignored`), `cargo deny check`, `cargo audit --deny warnings`.
- **Windows:**
  - clippy `-D warnings` cho target `x86_64-pc-windows-gnu` sạch;
  - binary cross-build chạy trực tiếp trên Windows 11: 13 test qua, `rustpilot doctor` tự tìm thấy Chrome, spike CDP qua 9/9 với Chrome 159.0.8154.108.
- **Chưa kiểm:** build bằng toolchain MSVC (job `test (windows-latest)` của CI sẽ kiểm).

**Chi tiết: spike CDP.** Có 9 kiểm tra năng lực trên trang test cục bộ, tất cả đạt trên cả Linux và Windows. Trên site thật, đo được 9/10 site; BBC trả `ERR_CONNECTION_REFUSED` từ mạng thử nghiệm.

- **Năng lực 1–4** (context riêng, navigate/lifecycle, AX tree + DOMSnapshot, screenshot) đã chạy trên cả 9 site.
- **Năng lực 5–6** (chuột/bàn phím, screencast, dialog/tab mới/download) mới chạy trên trang test, chưa chạy trên site thật. Muốn kiểm trên site thật thì cần kịch bản riêng cho từng site, và một số thao tác như tải file hay mở popup có tác dụng phụ trên site công khai. Đề xuất: làm việc này bằng fixture site ở Phase 1 (plan mục 10.3).

## 2. Đã làm

| Hạng mục | Vị trí |
|---|---|
| Workspace, toolchain 1.100.1, lint dùng chung, rustfmt, clippy | `Cargo.toml`, `rust-toolchain.toml`, `rustfmt.toml`, `clippy.toml` |
| Khung 14 crate `rp-*` cùng CLI | `crates/`, `bins/rustpilot` |
| CI: fmt, clippy, nextest (Linux và Windows), test cần Chrome (Chrome for Testing), cargo deny, cargo audit | `.github/workflows/ci.yml`, `deny.toml` |
| Spike CDP | `spikes/cdp` |
| Spike LLM (mock, có thể chạy `--live`) | `spikes/llm` |
| So sánh `chromey` với `chromiumoxide` | ADR-001 |
| 5 ADR | `docs/adr/` |
| `rustpilot doctor`: Chrome, quyền ghi thư mục `runs`, credential (không in giá trị), kết nối tới API khi có `--online` | `bins/rustpilot/src/doctor.rs` |
| Quy tắc làm việc cho các phiên sau | `CLAUDE.md` |

## 3. Baseline hiệu năng

**Môi trường đo:**

- Máy và hệ điều hành: WSL2 Ubuntu 24.04, 16 nhân, 11 GB RAM.
- Trình duyệt: Chrome for Testing 159.0.8154.112 headless, viewport 1280×800.
- Build: release.
- Mạng: mạng của máy dev.

Mỗi site mở trong một browser context mới. Sau khi load, spike chờ 500 ms rồi mới capture. AX tree và DOMSnapshot được chụp tuần tự; perception sau này sẽ chụp song song (plan mục 4.5).

### 3.1 Theo từng site

| Site | Load (ms) | AX (ms) | Node AX | DOMSnapshot (ms) | Node DOM | Screenshot JPEG (ms) | Phần tử tương tác | Token ước tính |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| example.com | 455 | 12 | 37 | 1 | 35 | 36 | 1 | 7 |
| en.wikipedia.org/wiki/Rust_(programming_language) | 1582 | 982 | 24357 | 271 | 20589 | 91 | 1704 | 13088 |
| github.com/rust-lang/rust | 2155 | 65 | 2073 | 36 | 3446 | 74 | 216 | 2015 |
| news.ycombinator.com | 2075 | 47 | 1463 | 15 | 1203 | 34 | 198 | 1610 |
| docs.rs/tokio | 1734 | 52 | 2301 | 17 | 1820 | 40 | 120 | 855 |
| developer.mozilla.org/…/HTML | 819 | 30 | 1106 | 15 | 3630 | 52 | 142 | 1149 |
| bbc.com/news | lỗi: `ERR_CONNECTION_REFUSED` | | | | | | | |
| vnexpress.net | 5407 | 208 | 4906 | 121 | 15018 | 81 | 728 | 9296 |
| tuoitre.vn | 5549 | 436 | 5028 | 93 | 12815 | 76 | 580 | 8405 |
| thegioididong.com | 2822 | 139 | 5043 | 85 | 5288 | 114 | 555 | 6477 |

### 3.2 Tổng hợp (9 site)

| Chỉ số | p50 | p95 |
|---|---:|---:|
| Capture AX tree (ms) | 65 | 982 |
| Capture DOMSnapshot (ms) | 36 | 271 |
| AX + DOMSnapshot, tuần tự (ms) | 101 | 1253 |
| Screenshot JPEG q75 (ms) | 74 | 114 |
| Token ước tính của observation | 2015 | 13088 |

Với 9 mẫu, p95 theo nearest-rank chính là giá trị lớn nhất (Wikipedia).

### 3.3 Theo kích thước trang (yêu cầu của plan)

| Cỡ trang | Ví dụ | Capture AX |
|---|---|---:|
| ~1k node | MDN (1.106 node) | 30 ms |
| ~5k node | thegioididong (5.043), vnexpress (4.906), tuoitre (5.028) | 139–436 ms |
| ~20k+ node | Wikipedia (24.357) | 982 ms |

### 3.4 Các chỉ số khác

- **Độ trễ một lệnh CDP khứ hồi** (`Browser.getVersion`, 50 lần): p50 0,26 ms, p95 0,35 ms trên Linux; p50 0,13 ms, p95 0,18 ms trên Windows.
- **RAM Chrome mỗi context:** mở 5 site trong 5 context, RSS của Chrome tăng từ 1170 MB lên 2248 MB, tức khoảng **216 MB mỗi context**. Đây là cận trên, vì RSS đếm trùng các trang nhớ dùng chung. Phase 6 nên đo lại bằng PSS hoặc cgroup.
- **Screencast:** khoảng 21 fps, frame JPEG q60 trung bình 23 KB, tức khoảng 480 KB/s mỗi phiên khi trang có animation.
- **Screenshot 1280×800:** JPEG 16 KB, PNG 12–14 KB, 1.334 token ảnh.

### 3.5 Cách ước tính token

Mỗi phần tử AX có role tương tác (button, link, textbox, …) và không bị ignore được tính thành một dòng `role "tên" [ref_N]`, với tên cắt còn 80 ký tự. Số token xấp xỉ bằng số ký tự chia 4. Cách này đếm thiếu với tiếng Việt và chưa lọc theo viewport hay độ hiển thị. Phase 1 thay bằng serializer thật và đếm bằng `count_tokens`.

## 4. Nhận xét và việc mang sang Phase 1

1. **Cần ngân sách cho observation.**
   - Trang lớn (Wikipedia, báo điện tử Việt Nam) cho 6–13 nghìn token nếu liệt kê mọi phần tử tương tác.
   - Perception phải lọc theo viewport và độ hiển thị và cắt theo ngân sách ký tự (plan mục 4.5, bước 2 và 5); phần còn lại để `read_page filter="all"` hoặc `scroll` lấy khi cần.
   - Đề xuất ngân sách mặc định khoảng 3 nghìn token mỗi observation, rồi hiệu chỉnh bằng benchmark.
2. **Capture AX tree là chi phí chính trên trang lớn** (p95 khoảng 1 giây). Ba hướng xử lý:
   - chụp AX song song với DOMSnapshot;
   - với trang trên 10 nghìn node, cân nhắc `Accessibility.getPartialAXTree` hoặc giới hạn độ sâu;
   - chỉ chụp lại khi có thay đổi DOM.
3. **Load chậm ở các site Việt Nam** (5–6 giây tới sự kiện load). Auto-wait của agent nên dựa vào network idle hoặc ổn định DOM thay vì sự kiện `load`, và đặt timeout cấp bước.
4. **Ba bài học cho `rp-browser`** (chi tiết trong ADR-001):
   - mỗi phiên tạo profile tạm riêng và xoá khi đóng;
   - xử lý dialog song song với lệnh input;
   - tự giữ id của browser context.

## 5. Bảo mật

- **API key.** Credential chỉ đọc từ `ant auth login` hoặc `ANTHROPIC_API_KEY`. `doctor` không in giá trị. `.gitignore` chặn `.env*`, `*.pem`, `*.key`, `runs/`, `artifacts/`, `spikes/cdp/out/`.
- **Profile Chrome.** Mỗi lần chạy có profile tạm riêng và profile bị xoá khi kết thúc. Đã kiểm tra trên Linux và Windows: không còn thư mục `rustpilot-spike-*` sau khi chạy. Không làm vậy thì chromey sẽ dùng chung thư mục `chromey-runner` giữa các lần chạy.
- **URL cho `navigate`.** Spike LLM chỉ chấp nhận `http`/`https` và từ chối `javascript:`, `file:`, `data:`. Có unit test cho việc này.
- **Dependency.** `cargo deny` (advisory, giấy phép, nguồn) và `cargo audit --deny warnings` đều qua với 314 crate trong `Cargo.lock`.
- **Còn mở:** repo chưa có file LICENSE. Các crate trong workspace đang được miễn kiểm giấy phép (`[licenses.private] ignore = true`) cho tới khi chủ repo chọn giấy phép.

## 6. Việc chủ repo cần làm

1. Push nhánh `phase-0`, mở PR và xem CI. Cần đặc biệt để ý hai job: `test (windows-latest)` (MSVC) và `browser tests` (Chrome for Testing trên runner).
2. Chạy spike LLM với API thật: `ant auth login` rồi `cargo run -p spike-llm -- --live`. Đánh dấu tiêu chí 3 là đạt nếu không có lỗi 400.
3. Duyệt hoặc góp ý 5 ADR rồi đổi trạng thái thành "Đã duyệt".
4. Chọn giấy phép cho dự án (ví dụ MIT OR Apache-2.0), thêm `license` vào `[workspace.package]` và bỏ miễn trừ trong `deny.toml`.
