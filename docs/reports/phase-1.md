# Báo cáo Phase 1: MVP, single agent CLI

- **Ngày:** 2026-12-21
- **Nhánh:** `phase-1`
- **Phạm vi:** IMPLEMENTATION_PLAN.md mục 9, Phase 1

> **Cập nhật 2026-12-22:** PR #2 đã được merge vào `main`; cả 6 job CI đều xanh, gồm `test (windows-latest)`. Hai tỷ lệ thành công vẫn chưa đo (mục 5).

Phần code đã xong và chạy được với Chrome thật. **Hai tỷ lệ thành công (≥ 80% fixture, ≥ 50% site thật) chưa đo được**, vì máy phát triển không có credential của model. Phase 1 chỉ được coi là qua cổng khi chủ repo chạy hai lệnh ở mục 5.

## 1. Tiêu chí nghiệm thu

| Tiêu chí | Kết quả | Bằng chứng / còn thiếu |
|---|---|---|
| Bộ fixture ≥ 20 task, ≥ 80% thành công (trung bình 3 lần) | **Chưa đo** | Đã có 30 task trong `tests/suites/fixtures.yaml` và lệnh `rustpilot eval`. Cần credential. |
| Bộ 10 task site thật, ≥ 50% thành công | **Chưa đo** | Đã có `tests/suites/real-10.yaml`; phần lớn đáp án đã đối chiếu với trang gốc ngày 2026-12-21. Cần credential. |
| Không panic trong 100 lần chạy liên tiếp | **Đạt với model giả lập** | 20 vòng × 5 kịch bản đầu-cuối trên Chrome thật: 100/100 qua, 0 panic. Chưa chạy với model thật. |
| Chrome crash → `Failed{BrowserCrashed}`, process vẫn sống | **Đạt** | 60/60 lượt sau khi sửa lỗi treo (mục 3). |
| Mọi hành động khớp từ khoá nhạy cảm đều hỏi xác nhận (15 trường hợp) | **Đạt** | Test `sensitive_actions_require_approval` trong `rp-policy`. |
| Trace đủ để đọc lại từng bước | **Đạt** | `events.jsonl`, `transcript.json`, ảnh từng bước; mật khẩu và key được che, có test. |

Kiểm tra tại máy (WSL Ubuntu 24.04): fmt và clippy sạch; 75 test thường và 23 test cần Chrome đều qua; `cargo deny` và `cargo audit` sạch; `cargo check` cho Windows (`x86_64-pc-windows-gnu`) sạch. Trên Windows, job CI `test (windows-latest)` của PR #2 đã chạy và qua.

Độ phủ theo dòng: `rp-core` 86%, `rp-perception` 92%, `rp-policy` 90% (yêu cầu ≥ 80%).

## 2. Đã làm

| Hạng mục | Vị trí |
|---|---|
| Kiểu dùng chung: 27 thao tác trình duyệt, sự kiện, giới hạn, các port | `crates/rp-core` |
| Đọc trang: ghép AX tree và DOM, lọc phần ẩn, đánh số phần tử, `find` không phân biệt dấu | `crates/rp-perception` |
| Điều khiển Chrome: chờ tự động, kiểm tra trước khi bấm, tab, popup, dialog, download | `crates/rp-browser` |
| Model: Claude (streaming, browser toolset), OpenAI-compatible, ghi và phát lại cassette | `crates/rp-llm`, `config/llm.toml` |
| Vòng lặp agent, ngân sách, `ask_human`, judge, trace đã che bí mật | `crates/rp-agent`, `prompts/` |
| Chính sách an toàn: URL, địa chỉ nội bộ, hành động nhạy cảm | `crates/rp-policy`, `config/policies/default.toml` |
| Site mẫu, scripted LLM, định dạng bộ task | `crates/rp-testkit`, `tests/` |
| Lệnh `run` và `eval`; hướng dẫn sử dụng | `bins/rustpilot`, `README.md` |

## 3. Lỗi đáng chú ý đã tìm ra và sửa

- **Treo vĩnh viễn khi Chrome chết đúng lúc.** Gặp một lần sau hơn 100 lượt. `chromey` không kết thúc vòng xử lý khi kết nối đóng gọn gàng, và các lệnh cấp trình duyệt không có giới hạn thời gian. Nay có một tác vụ canh tiến trình Chrome và mỗi lệnh cấp trình duyệt bị giới hạn 15 giây.
- **Sót thư mục profile sau khi Chrome chết**, do process con còn ghi file. Nay việc xoá được lặp lại cho tới khi thư mục biến mất.
- **Mật khẩu lọt vào `events.jsonl`.** Nay giá trị được đăng ký là bí mật trước khi ghi sự kiện.
- **`RP_CHROME_NO_SANDBOX=1` làm `run` và `eval` báo lỗi tham số.** Đã sửa.

## 4. Hiệu năng

Môi trường: WSL2 Ubuntu 24.04, 16 nhân, 12 GB RAM, Chrome for Testing 159 headless, build release. Đây không phải máy chuẩn của plan.

| Chỉ số | Ngưỡng | Đo được | Kết quả |
|---|---|---|---|
| Observe, trang 4.974 node | p95 < 250 ms | p50 219–244 ms, p95 261–325 ms (4 lượt đo, mỗi lượt 40 lần) | **Không đạt** |
| Phần xử lý Rust của perception, 5.000 node | p95 < 20 ms | p95 3,3 ms | Đạt |
| RSS của RustPilot, 1 task | < 60 MB | 15–46 MB với trang tới khoảng 4.300 node; đỉnh 256 MB với bài Wikipedia về Rust (hơn 20.000 node) | **Không đạt với trang rất lớn** |
| Khởi động → navigate đầu tiên | < 3 s | Bước 1 bắt đầu sau 1,3 s kể từ khi tạo task (gồm cả tải trang và chờ ổn định; chưa gồm khởi động Chrome) | Chưa đo riêng |
| Overhead mỗi bước | p95 < 300 ms | Chưa tách được khỏi thời gian chờ mạng | Chưa đo |
| Token observation trung bình | < 6k | Cần chạy với model thật | Chưa đo |

- Phần lớn thời gian observe là Chrome tạo AX tree và DOM snapshot. Bỏ một lần chuyển đổi JSON thừa đã giảm p50 từ 342 xuống 278 ms trên trang 5.524 node.
- RAM tăng theo kích thước câu trả lời JSON từ Chrome. Đề xuất: xử lý cả hai chỉ số cùng iframe và trang lớn ở Phase 3.

## 5. Việc chủ repo cần làm

1. `ant auth login`, hoặc đặt `ANTHROPIC_API_KEY`.
2. Thử một task rẻ trước:
   ```sh
   cargo run --release -p rustpilot -- eval --suite tests/suites/fixtures.yaml --only search-author
   ```
3. Đo hai tiêu chí còn thiếu. Lệnh đầu chạy 90 lượt, lệnh sau 30 lượt. Mỗi lượt dừng khi vượt `--max-cost` (có thể lố một lần gọi model), nên trần chi phí khoảng **27 USD** và **9 USD** với giá trị dưới đây; bước 2 cho biết chi phí thật của một task:
   ```sh
   cargo run --release -p rustpilot -- eval --suite tests/suites/fixtures.yaml --repeat 3 --max-cost 0.3 --min-success 0.8
   cargo run --release -p rustpilot -- eval --suite tests/suites/real-10.yaml --repeat 3 --max-cost 0.3 --min-success 0.5
   ```
   Nếu nhiều task trượt vì hết ngân sách, tăng `--max-cost`. Kết quả nằm ở `runs/eval-*.json`.

## 6. Khác với thiết kế trong plan

| Plan | Đã làm | Lý do |
|---|---|---|
| 7.4: `LlmProvider::turn(&Conversation)` | Mỗi phiên `LlmSession` tự giữ hội thoại | Giữ nguyên từng block của provider, dễ bảo đảm append-only (ADR-003) |
| Adapter OpenAI streaming | Gọi không streaming | Chỉ dành cho model local ở phase này |
| Ghép vào Chrome đang chạy (attach) | Chỉ tự khởi động Chrome | Mỗi task phải dùng profile tạm riêng |
| Nhận xét của judge | Gửi dưới dạng tin nhắn user, có tiền tố `[RustPilot]` | API không cho đặt tin nhắn system ngay sau lượt của model |
| Lệnh `eval` ở Phase 3 | Làm bản tối giản ngay | Cần để đo tiêu chí nghiệm thu của Phase 1 |

Từ Phase 2, `doctor` tìm Chrome bằng cùng danh sách đường dẫn với agent (`rp_browser::chrome_candidates`).
