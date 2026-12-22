# Báo cáo Phase 3: Độ tin cậy (vision, tự đánh giá, retry, bộ nhớ)

- **Ngày:** 2026-12-22
- **Nhánh:** `phase-3`
- **Phạm vi:** IMPLEMENTATION_PLAN.md mục 9, Phase 3

Agent giờ có:
- lập kế hoạch trước khi làm, có tiêu chí thành công;
- bước kiểm tra câu trả lời theo tiêu chí và bằng chứng;
- gợi ý phục hồi khi thao tác lỗi;
- phát hiện vòng lặp;
- tự thử lại khi API quá tải;
- dọn context và compaction cho task dài;
- bộ nhớ trong task (`save_finding`) và mẹo theo tên miền giữa các task.

Trình duyệt đọc được iframe cùng site, shadow DOM, ảnh chụp có khung đánh số, và quy đổi toạ độ khi ảnh bị thu nhỏ. Bộ fixture có 44 task; bộ `real-50` được soạn mới.

Mọi thứ đều có test tự động với model giả lập và Chrome thật. **Chưa đo tỷ lệ thành công nào với model thật** vì máy phát triển chưa có credential: lệnh `ant` trên PATH là Apache Ant, và `ANTHROPIC_API_KEY` chưa đặt. Theo CLAUDE.md, các tiêu chí cần model thật hoặc website thật được ghi là chưa đo; lệnh đo ở mục 5.

## 1. Tiêu chí nghiệm thu

| Tiêu chí | Kết quả | Bằng chứng |
|---|---|---|
| Bộ fixture mở rộng (≥ 40 task, gồm SPA, iframe, shadow DOM, infinite scroll, phần tử chập chờn): ≥ 90% | **Bộ task xong, chưa đo** | `tests/suites/fixtures.yaml` có 44 task (thêm 14). Sáu site mới: `spa`, `iframes`, `shadow-dom`, `infinite-scroll`, `canvas`, `flaky`. Đáp án của từng task được kiểm tra bằng cách đọc mã fixture. Phần trình duyệt của các mẫu khó có test Chrome riêng (mục 2). |
| `real-50` ≥ 70% (trung bình 3 lần), kèm phân loại lỗi | **Bộ task và báo cáo xong, chưa đo** | `tests/suites/real-50.yaml` gồm 10 task của `real-10` và 40 task mới. Đáp án của 40 task mới được đối chiếu với trang thật ngày 2026-12-22. `eval --runs 3` ghi báo cáo JSON và Markdown, có khoảng tin cậy và phân loại lỗi. |
| Recovery tự xử lý ≥ 50% lỗi phục hồi được | **Cơ chế xong, chưa đo với model thật** | `recovery.rs` phân loại lỗi và chọn gợi ý hoặc lập lại kế hoạch. `failed_actions_get_recovery_hints_and_count_as_recovered` kiểm tra luồng này. Báo cáo eval có dòng "Recovery" tính tỷ lệ. |
| Loop detection báo nhầm < 5% trên task thành công | **Đạt trên corpus, chưa đo thật** | 8 trace hợp lệ không bị báo, 5 trace bị kẹt đều bị phát hiện (`ordinary_work_is_never_flagged`, `stuck_agents_are_flagged`). Run 60 bước với thao tác khác nhau không bị báo. Báo cáo eval đếm "loops in passed runs" để đo trên run thật. |
| Task 60 bước không vượt context, chi phí gần tuyến tính | **Đạt với model giả lập** | `a_sixty_step_run_stays_linear`: 61 lượt, chi phí đúng 61 × chi phí một lượt, không lặp vòng. Context editing (dọn kết quả tool cũ từ 60k token, giữ 6 lượt gần nhất, không dọn `save_finding`/`update_plan`/`ask_human`) và compaction ở 150k token được gửi đúng (`context_management_is_requested_and_compaction_blocks_are_kept`). Chưa chạy với API thật. |
| Site hints giảm số bước ≥ 15% trên task lặp cùng domain | **Cơ chế xong, chưa đo** | `site_hints_are_shown_confirmed_and_learned`: mẹo được hiện, được học từ run thành công, tăng độ tin cậy khi thành công, giảm khi thất bại. Lệnh đo ở mục 5. |
| Baseline trên tập con WebVoyager | **Chưa làm** | Cần website thật, model thật, và một bộ chấm theo LLM vì WebVoyager không có đáp án cố định. Đề xuất làm thành việc riêng. |

Kiểm tra trên máy phát triển (WSL Ubuntu 24.04, Chrome for Testing):

- fmt sạch; clippy sạch cho toàn workspace và cho `rp-web` trên `wasm32`.
- 182 test thường và 39 test cần Chrome đều qua.
- `cargo deny` và `cargo audit` sạch.
- `cargo check` cho Windows (`x86_64-pc-windows-gnu`) sạch.

## 2. Đã làm

- **`rp-memory` (crate mới):**
  - `WorkingMemory`: findings của task, tối đa 50 mục, mỗi mục 1.000 ký tự;
  - `HintStore`: mẹo theo tên miền trong một file JSON, ghi nguyên tử. Có TTL 30 ngày và điểm tin cậy: bắt đầu 0,5; thành công +20%; thất bại ×0,6; dưới 0,15 thì xoá. Mỗi tên miền giữ tối đa 20 mẹo và hiện tối đa 5;
  - `render_hints` bọc mẹo trong `<site_hints trust="untrusted">` kèm lời nhắc đây là dữ liệu.
- **`rp-agent`:**
  - `planner.rs`: tạo tiêu chí thành công và kế hoạch bằng structured output trước bước đầu; tool `update_plan`; lập lại kế hoạch khi kẹt;
  - `evaluator.rs` (đổi tên từ `judge.rs`, vẫn có alias `judge`): verdict `{verdict, missing, feedback}`; bằng chứng gồm tiêu chí, findings, URL, tiêu đề và các quan sát gần nhất; tối đa 2 lượt làm lại;
  - `recovery.rs`: phân loại lỗi (ref hết hạn, phần tử không thao tác được, lỗi tải trang, timeout, bị policy chặn, input sai). Mỗi loại có gợi ý riêng; 4 lượt lỗi liên tiếp hoặc tải trang lỗi 2 lần thì lập lại kế hoạch;
  - `loop_detect.rs`: hash của (URL, fingerprint trang, member, target) trong cửa sổ 6 bước. Toạ độ được làm tròn theo ô 16 px. Lần kẹt đầu tiên nhận gợi ý, các lần sau thì lập lại kế hoạch. Có thêm tín hiệu "4 thao tác liên tiếp không làm trang đổi";
  - retry lỗi API tạm thời (429, 5xx, 529, mất kết nối) với backoff 2 → 4 → 8 → 16 giây, không tính vào số bước, có `SystemHint` mỗi lần;
  - sau compaction, agent nhắc lại kế hoạch và findings bằng system message;
  - `find` bằng model (`LlmFinder`, effort `low`, tối đa 20 kết quả). Kết quả được đối chiếu với danh sách ứng viên, nên ref bịa ra bị bỏ;
  - `RunStats`: chi phí judge và helper, lỗi và số lỗi đã phục hồi, vòng lặp, replan, retry, compaction, số mẹo đã hiện;
  - `setup.rs` gom cấu hình mặc định cho CLI và server.
- **`rp-llm`:**
  - context editing `clear_tool_uses_20250919` và compaction `compact_20260112`, kèm beta header. Khối compaction được giữ nguyên trong lịch sử (append-only);
  - `LlmError::Retryable`: lỗi tạm thời được báo riêng để agent retry có backoff trong thời hạn của task. SDK vẫn tự retry 2 lần nhanh trước đó, vì client được tạo bằng `Client::from_env()` (cách đọc credential từ `ant auth login`);
  - test hợp đồng: 529 ba lần rồi 400; wiremock trả 429/500/529 qua HTTP thật rồi thành công.
- **`rp-perception`:**
  - `vision.rs`: thu ảnh về tối đa 1568 px cạnh dài và 1,15 MP, kèm hệ số quy đổi toạ độ;
  - `som.rs`: vẽ khung màu và số (font bitmap 3×5) lên ảnh; số N là `ref_N`; tối đa 200 khung;
  - `diff.rs`: liệt kê phần tử xuất hiện hoặc biến mất sau thao tác;
  - `frames.rs`: frame nào ở dưới một điểm (có clip theo frame cha);
  - encode JPEG chuyển sang crate `jpeg-encoder`, nhanh gấp khoảng 2 lần (mục 3).
- **`rp-browser`:**
  - **iframe:**
    - frame cùng site, kể cả frame lồng nhau: AX tree của từng frame được treo dưới phần tử `<iframe>`; toạ độ DOM được dời về hệ toạ độ trang chính. `read_page`, `find`, click, `type`, `form_input` và `get_page_text` dùng được như với trang thường;
    - frame khác site: có ghi chú trong `read_page` và `get_page_text`, và click theo toạ độ đi tới được frame (có test);
  - **shadow DOM:** AX tree đã có sẵn. `get_page_text` đi theo flat tree (shadow root, slot), vì `innerText` không vào shadow root;
  - **vision:**
    - chế độ `auto`, `always` hoặc `never`;
    - ảnh có Set-of-Mark;
    - toạ độ model đưa theo pixel ảnh được quy đổi về CSS pixel;
    - `zoom` cũng được thu nhỏ theo cùng giới hạn;
  - **thay đổi của trang:** sau mỗi thao tác, kết quả liệt kê phần tử thêm hoặc mất;
  - **`fingerprint()`:** hash của URL, tiêu đề, vị trí cuộn, text và giá trị ô nhập, dùng cho loop detection;
  - **download:** chặn file chạy được, huỷ và xoá file vượt giới hạn (mặc định 100 MB), báo lý do cho model.
- **`rp-core`:** kiểu `Plan`, event `PlanUpdated`, trait `SemanticFind`, `BrowserAction::map_coordinates`.
- **`rp-store` và `rp-server`:**
  - `delete_screenshots` xoá ảnh theo task hoặc theo tuổi; file chỉ bị xoá khi không còn bước nào dùng;
  - server tự xoá ảnh cũ hơn 30 ngày, 6 giờ một lần;
  - route `DELETE /api/v1/tasks/{id}/screenshots`.
- **CLI:**
  - cờ `--vision`, `--no-set-of-mark`, `--no-plan`, `--no-llm-find`, `--memory-file` và `--no-memory`;
  - lệnh `memory list|forget|purge` và `gc`;
  - `eval --runs N` (alias của `--repeat`). Báo cáo JSON và Markdown có:
    - khoảng tin cậy Wilson 95% và tỷ lệ của từng lần chạy;
    - số bước;
    - token, tỷ lệ cache read;
    - chi phí trên mỗi task hoàn thành, phần chi phí của judge và helper;
    - tỷ lệ phục hồi, số vòng lặp trong run thành công;
    - phân loại lỗi.
- **Fixture:**
  - sáu site mới;
  - trang `downloads` (file sinh bằng blob, không có file nhị phân trong repo);
  - `iframes/fixed.html` và `canvas/index.html?fixed` để test bấm theo toạ độ.

Test mới đáng chú ý:

- `rp-agent/tests/agent_features.rs`, 12 test: planner và replan, `update_plan`/`save_finding` tới judge, retry, recovery, compaction, site hints, run 60 bước.
- 11 test Chrome mới trong `rp-browser/tests/chrome.rs`: iframe cùng site và khác site, shadow DOM, Set-of-Mark khớp ref, viewport 1920×1080 bị thu nhỏ rồi bấm đúng ghế trên canvas, chế độ vision, page diff, `find` bằng model giả và fallback, fingerprint, download, đo hiệu năng.

Lỗi tìm ra trong lúc làm:

- Loop detection đọc `ref` và `coordinate` ở cấp ngoài cùng của input, trong khi schema thật lồng chúng trong `target`. Kết quả là mọi cú click đều bị coi như giống nhau, và run 60 bước bình thường bị báo kẹt 13 lần. Đã sửa; có test theo schema thật.
- Gợi ý recovery cho input sai mô tả toạ độ là `[x, y]`, sai so với schema `{"type": "coordinate", "x", "y"}`. Đã sửa.
- `checkVisibility()` trả về false cho `<slot>` (vì `display: contents`), nên nội dung được slot vào bị bỏ khỏi text. Đã sửa.

## 3. Hiệu năng

| Chỉ số | Ngưỡng | Đo được | Cách đo |
|---|---|---|---|
| SoM: 200 khung trên ảnh 1280×800 + encode JPEG | p95 < 30 ms | p95 **16,9 ms**, p50 15,2 ms | Gồm cả decode ảnh gốc. Bản release, 40 lần (`set_of_mark_with_200_boxes_is_fast`). Với encoder của crate `image`, p95 là 34,3 ms, không đạt; vì vậy chuyển sang `jpeg-encoder`. |
| Screenshot + resize + encode | p95 < 150 ms | p95 **89 ms**, p50 84 ms | Cửa sổ 1920×1080, thu còn khoảng 1430×804. Gồm cả thời gian Chrome chụp. Bản release, 20 lần (`screenshot_resize_encode_is_fast`). |
| Tỷ lệ cache read (task ≥ 10 bước) | ≥ 70% | **Chưa đo** | Cần API thật. Báo cáo eval có dòng "Cache read ratio". |
| Token trung bình mỗi task hoàn thành (real-50) | Giảm ≥ 20% so với cuối Phase 1 | **Chưa đo** | Phase 1 cũng chưa có số đo, nên chưa có mốc để so. |
| Overhead của judge | ≤ 15% tổng chi phí | **Chưa đo** | Báo cáo eval có dòng "Judge / helper share". Judge chạy cùng model với effort `low`, `max_tokens` ≤ 4.096. |

## 4. Bảo mật

- **Mẹo theo tên miền:**
  - được lọc ký tự điều khiển và `<>`, giới hạn 300 ký tự;
  - luôn nằm trong khối `<site_hints trust="untrusted">`, không bao giờ vào system prompt;
  - xoá theo tên miền được (`memory forget`);
  - file mặc định `memory/` nằm trong `.gitignore`.
- Bước học mẹo yêu cầu không ghi dữ liệu cá nhân và không ghi đáp án của task. Đây là yêu cầu trong prompt, không phải bộ lọc.
- **Download:**
  - vào thư mục cách ly của từng lần chạy và không bao giờ được mở;
  - đuôi chạy được (`.exe`, `.msi`, `.bat`, `.sh`, `.ps1`, `.jar`, `.bin`…) bị chặn, kể cả dạng `.pdf.exe` và dạng có dấu chấm cuối;
  - file vượt giới hạn bị huỷ và xoá.
- Ảnh chụp: mặc định giữ 30 ngày (`serve` tự dọn, `gc` cho CLI). Có xoá theo task.
- Nội dung iframe khác site không được đọc. Model chỉ thấy nó qua ảnh chụp; thao tác theo toạ độ vẫn qua policy như mọi click.
- `find` bằng model chỉ trả về ref có trong danh sách ứng viên.

## 5. Việc chủ repo cần làm trên máy thật

1. Đăng nhập rồi chạy hai bộ chính, mỗi bộ 3 lần:

   ```sh
   ant auth login   # hoặc đặt ANTHROPIC_API_KEY
   cargo run --release -p rustpilot -- eval --suite tests/suites/fixtures.yaml --runs 3 --no-memory
   cargo run --release -p rustpilot -- eval --suite tests/suites/real-50.yaml --runs 3 --no-memory
   ```

   Mỗi lần chạy tạo `runs/eval-*.md`. Trong file này có các số cho tiêu chí 1 đến 4, tỷ lệ cache read và phần chi phí của judge. Hai bộ có 94 task × 3 lần; với `--max-cost 1` mặc định, chi phí tối đa là 282 USD, thực tế thấp hơn nhiều.
2. Đo tác dụng của site hints. Dùng một file mẹo riêng, chạy một lượt để học, rồi so với lượt không có mẹo:

   ```sh
   T=books-poetry-count,books-humor-cheapest,books-mystery-count,books-page3-first,books-attic-stock
   cargo run --release -p rustpilot -- eval --suite tests/suites/real-50.yaml --only $T --runs 3 --no-memory
   cargo run --release -p rustpilot -- eval --suite tests/suites/real-50.yaml --only $T --memory-file runs/hints-test.json
   cargo run --release -p rustpilot -- eval --suite tests/suites/real-50.yaml --only $T --runs 3 --memory-file runs/hints-test.json
   ```

   So "Mean steps (passed runs)" của lệnh đầu và lệnh cuối. Tiêu chí là giảm ≥ 15%.
3. Chạy một task dài, khoảng 60 bước, với `-v`, để xem context editing và compaction thật. Trong log phải có dòng "The conversation was compacted" và không có lỗi 400.
4. Chạy thử `serve` và xem timeline có hiện kế hoạch (bước "Plan").
5. Chấp thuận hoặc từ chối license IJG của `jpeg-encoder` (mục 6). Nếu từ chối, quay lại encoder của `image`. Khi đó SoM p95 là khoảng 34 ms, vượt ngưỡng 30 ms.

## 6. Khác với thiết kế trong plan

| Plan | Đã làm | Lý do |
|---|---|---|
| Iframe khác origin qua `Target.setAutoAttach` + flatten session | Frame cùng site đọc đầy đủ. Frame khác site có ghi chú, ảnh chụp, và click theo toạ độ đi tới được, nhưng không đọc được AX tree. | chromey 3.0 có tự attach frame khác site, nhưng không cho gửi lệnh tới session của frame đó: `Browser::get_page` báo không tìm thấy, và `PageSender` là private. Muốn làm đủ phải sửa chromey hoặc mở thêm một kết nối CDP thô. Đề xuất làm thành việc riêng. |
| `vision = auto` tự đính kèm ảnh khi trang có canvas, khi thao tác DOM lỗi liên tiếp, hoặc khi task mang tính thị giác | `auto` = model tự gọi `screenshot` khi cần. Ghi chú về frame khác site và gợi ý recovery hướng model sang ảnh chụp. | Đính kèm ảnh tự động tốn token mỗi bước. Nên quyết định khi đã có số đo thật. |
| Recovery engine tự thực hiện chiến lược (đóng overlay, back, mở lại context…) | Recovery gửi gợi ý cho model hoặc lập lại kế hoạch; model tự làm. | Tự thao tác thay model dễ làm sai trên trang lạ, và model không biết trang đã đổi vì đâu. |
| `computer_toolset_20260801` cho trang canvas (tuỳ chọn) | Chưa làm | Canvas dùng được qua ảnh chụp và click theo toạ độ (có test với viewport 1920×1080). |
| Chaos: `Network.emulateNetworkConditions` | Chưa làm. Đã có: kill Chrome giữa task (từ Phase 1), wiremock 429/500/529, fixture `flaky` (lỗi 503 và phần tử tạo lại liên tục, có seed). | |
| Record/replay cassette trong CI | Cơ chế có từ Phase 1 (`--record`/`--replay`). Chưa có cassette thật để commit. | Cần model thật để ghi. |
| Planner, `find`, judge, học mẹo dùng model rẻ | Cùng model của agent (`claude-opus-5-5`), effort `low`, `max_tokens` ≤ 4.096 | CLAUDE.md chốt model mặc định; giảm chi phí bằng effort. |

Ngoài plan:

- Thêm dependency `jpeg-encoder`. `deny.toml` cho phép thêm license IJG (permissive, yêu cầu ghi công khi phân phối bản build; đã ghi trong README).
- `ScriptedProvider` (rp-testkit) ghi lại các request structured và có thể giả lỗi ở lượt tiếp theo.
- `RawSnapshot.frames` và `FrameBox.{url, readable}`.

## 7. Còn lại và rủi ro

- Mọi con số về tỷ lệ thành công, token và chi phí đều chưa có. Mức đặt cho context editing (60k token, giữ 6 lượt) và compaction (150k) là phỏng đoán, cần chỉnh theo số đo.
- `get_page_text` trên trang có shadow DOM dùng hàm đi cây tự viết thay `innerText`. Xuống dòng có thể khác `innerText` ở bố cục lạ.
- Phần tử nằm trong iframe nhưng bị cuộn khuất bên trong iframe vẫn được coi là đang hiện, vì chỉ clip theo viewport của trang chính.
- Các task trên site thật có thể hỏng khi site đổi nội dung. Đáp án được đối chiếu ngày 2026-12-21 (10 task cũ) và 2026-12-22 (40 task mới).
