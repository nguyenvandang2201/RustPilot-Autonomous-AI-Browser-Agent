# Báo cáo Phase 5: Research đa nguồn và multi-agent in-process

- **Ngày:** 2026-12-23
- **Nhánh:** `phase-5`
- **Phạm vi:** IMPLEMENTATION_PLAN.md mục 9, Phase 5

Phase này thêm:

- **Chế độ research** (`rp-research`): lập kế hoạch câu hỏi con, ghi dữ kiện kèm câu trích đã kiểm tra trên trang, khử trùng lặp, phát hiện mâu thuẫn, xếp hạng nguồn, viết báo cáo có trích dẫn, kiểm tra độ trung thực, xuất Markdown/JSON/CSV;
- **Orchestrator** (`rp-orchestrator`): `Supervisor` có hàng đợi ưu tiên, quota theo người dùng, cây task cha–con và huỷ dây chuyền; giới hạn theo tên miền; ngân sách cứng cho cả cây; tool `spawn_subagent`; robots.txt;
- **Browser pool** (`rp-browser`): N process Chrome × M context, lease RAII, tái chế context, khởi động lại process khi RSS vượt ngưỡng;
- **Bộ nhớ ngữ nghĩa** (`rp-memory`): embedder, chỉ mục vector chính xác, lưu và đọc lại từ đĩa;
- **Server và UI:** task research qua API, task con lưu dưới task cha, bảng dữ kiện cập nhật trực tiếp, tải báo cáo;
- **CLI:** `rustpilot research`, và `eval` chạy được bộ câu hỏi research.

Mọi tiêu chí đo được tại máy đều có test tự động, chạy với model giả lập, fixture site local và Chrome thật. Có ba việc cần máy thật hoặc credential, chưa làm:

- độ trung thực trên 20 câu hỏi với model thật (cần API key);
- soak 2 giờ (đã chạy 60 giây, xem mục 1);
- recall và tốc độ của embedder `multilingual-e5-small` (cần tải model; test có sẵn, đang `#[ignore]`).

## 1. Tiêu chí nghiệm thu

| Tiêu chí | Kết quả | Bằng chứng |
|---|---|---|
| 20 câu hỏi research có đáp án: 100% khẳng định có trích dẫn; judge xác nhận độ trung thực ≥ 90% | **Đạt về cơ chế; độ trung thực với model thật chưa đo** | Câu nào của báo cáo cũng mang chỉ số claim. Câu không có claim, hoặc reviewer kết luận không được nguồn hỗ trợ, bị bỏ khỏi báo cáo và ghi vào phần ghi chú (`review.rs`, `apply`). `tests/suites/research-20.yaml` có 20 câu hỏi kèm đáp án tham chiếu trên 8 trang fixture. Test `the_research_suite_is_valid_and_its_answers_are_on_the_sites` kiểm tra mọi đáp án có trên trang. `rustpilot eval` báo tỷ lệ câu có trích dẫn, số URL bịa và độ trung thực trung bình. Chạy với model thật là việc của chủ repo (mục 7). |
| Không có URL trích dẫn bịa (kiểm tra tự động) | **Đạt** | Bảo đảm từ lúc ghi: `record_finding` không nhận URL do model đưa. Nguồn là trang đang mở; trang đó phải nằm trong lịch sử truy cập của phiên; câu trích phải có trên trang (`extract.rs`). Cuối mỗi lần chạy, `check_citations` đối chiếu mọi nguồn của báo cáo với hợp các URL mà mọi researcher đã thăm. Test `research_fans_out_and_cites_only_visited_pages` (giả lập) và `research_on_fixture_sites_cites_only_pages_it_visited` (Chrome) kiểm tra ba trường hợp: trang bị robots.txt cấm không được mở; câu trích bịa bị từ chối; 0 URL nằm ngoài lịch sử. |
| Fan-out 4 sub-agent trên 4 nguồn ≤ 40% thời gian chạy tuần tự | **Đạt:** 0,27 trên Chrome (10,9 s tuần tự, 2,9 s song song); 0,29 với trình duyệt giả | `four_sub_agents_on_four_sources_beat_sequential_by_2_5x` (Chrome, có `RP_PERF_STRICT` thì ngưỡng 0,4, không có thì 0,6) và `four_sub_agents_take_well_under_40_percent_of_the_sequential_time` |
| 20 task song song trong 2 giờ: không rò context, không deadlock | **Đạt ở mức 60 giây; bản 2 giờ chưa chạy** | `twenty_parallel_sessions_soak_without_leaks_or_deadlocks`: 20 worker trên pool 4 × 5 lặp lease → navigate → đọc trang → trả (cứ 5 lần thì có 1 lần drop thay vì release). Test kiểm tra số context mở luôn ≤ 20 và về 0 khi kết thúc. Lease hoặc trang nào chờ quá 60 giây thì coi là deadlock. Kết quả 60 giây: 537 phiên, Chrome 632 → đỉnh 2.230 MB, 0 lần khởi động lại. `RP_SOAK_SECS=7200` cho bản 2 giờ. |
| Huỷ task cha → mọi task con dừng ≤ 5 s và giải phóng context | **Đạt:** 1,3 s trên Chrome, tính tới lúc mọi context đã đóng; 30 ms với trình duyệt giả; dưới 5 s qua API | `cancelling_a_research_stops_its_researchers_and_frees_their_contexts` (Chrome), `cancelling_the_research_stops_every_researcher_within_5_seconds`, `cancelling_a_research_task_stops_its_researchers` (server: mọi task con chuyển sang `cancelled`) |
| Semantic recall@5 ≥ 0,8 trên tập truy vấn có nhãn | **Đạt:** recall@5 0,95, recall@1 0,85 | `crates/rp-memory/tests/recall.rs`: 30 tài liệu, 20 truy vấn tiếng Việt và tiếng Anh, dùng `HashEmbedder`. Với `multilingual-e5-small`, test có sẵn (feature `fastembed`, `#[ignore]`) nhưng chưa chạy. |

Kiểm tra trên máy phát triển (WSL Ubuntu 24.04, Chrome for Testing):

- `cargo fmt` sạch; clippy sạch cho toàn workspace và cho `rp-web` trên `wasm32`;
- 300 test thường đều qua (thêm 61 so với Phase 4);
- 56 test cần Chrome đều qua (thêm 10);
- `cargo deny` sạch;
- `cargo audit --deny warnings` sạch, sau khi thêm RUSTSEC-2025-0057 (`fxhash` không còn bảo trì) vào danh sách bỏ qua (mục 5).

## 2. Đã làm

- **`rp-research`** (mới):
  - `plan.rs`: planner dùng structured outputs, tối đa 4 câu hỏi con × 5 từ khoá; model lỗi thì nghiên cứu cả câu hỏi như một câu hỏi con;
  - `text.rs`:
    - văn bản trang → các đoạn;
    - so câu trích với trang: chuẩn hoá dấu và khoảng trắng; các phần nối bằng `…` phải xuất hiện đúng thứ tự;
    - bọc dữ liệu web bằng `<… trust="untrusted">`;
  - `extract.rs`:
    - tool `record_finding`: nguồn lấy từ trang đang mở, phải nằm trong lịch sử truy cập, câu trích phải có trên trang;
    - tool `extract_structured`: schema do model đưa, giới hạn kích thước;
  - `blackboard.rs`: dữ kiện dùng chung, chặn trùng, tối đa 2.000;
  - `dedup.rs`: gom các dữ kiện cùng nói một điều. Chúng phải có số khớp nhau và độ giống Jaccard ≥ 0,6, kết hợp độ tin cậy kiểu noisy-or. Property test kiểm tra thứ tự đầu vào không đổi kết quả;
  - `conflict.rs`: cùng chủ đề nhưng số khác nhau thì là mâu thuẫn; cả hai bên được đánh dấu `disputed`;
  - `rank.rs`: điểm nguồn theo loại site (.gov, .edu, wiki…), cộng điểm khi nhiều nguồn xác nhận, trừ điểm phía yếu hơn của một mâu thuẫn;
  - `synthesize.rs`: viết báo cáo theo câu, mỗi câu gắn claim; model lỗi thì dùng báo cáo dự phòng (mỗi claim một câu);
  - `review.rs`: reviewer chấm từng câu, không có model thì so từ vựng; câu không được hỗ trợ bị bỏ;
  - `citations.rs`:
    - Markdown: escape HTML và ngoặc vuông;
    - JSON;
    - CSV: chặn công thức;
    - `check_citations`;
  - `robots.rs`: RFC 9309 (luật khớp dài nhất thắng, `Allow` thắng khi hoà, `*` và `$`), giới hạn 512 KiB.
- **`rp-orchestrator`** (mới):
  - `supervisor.rs`:
    - task gốc chờ slot theo ưu tiên và quota; task con chạy ngay (không chiếm slot, nên không thể deadlock cha–con);
    - huỷ dây chuyền qua `TaskControl::child`;
    - panic được báo thành `JobEnd::Panicked`;
  - `queue/memory.rs`, `quota.rs`, `dag.rs`: hàng đợi ưu tiên, quota theo người dùng, cây task có giới hạn độ sâu;
  - `scheduler.rs`: `DomainLimiter` giới hạn số request đồng thời và khoảng cách tối thiểu giữa hai request tới cùng một tên miền;
  - `budget.rs`: ngân sách cứng cho cả cây task. Task con giữ chỗ phần của mình trước khi chạy và không lấy được nhiều hơn phần còn lại của cha;
  - `polite.rs`: `PoliteExecutor` kiểm tra robots.txt trước mỗi `navigate` (cache 24 giờ, lỗi 5xx thì cấm 5 phút) và xin phép theo tên miền;
  - `crew.rs`: chạy các task con, mỗi task con có context riêng, một phần ngân sách, cùng policy và model với cha, không có `ask_human`;
  - `subagent.rs`: tool `spawn_subagent`, tối đa 8 task con, độ sâu tối đa 2; câu trả lời của task con được bọc là dữ liệu không tin cậy;
  - `research.rs`: lead → các researcher → báo cáo → kiểm tra trích dẫn → bộ nhớ ngữ nghĩa.
- **`rp-browser`:**
  - `pool.rs`:
    - lease RAII (drop là trả);
    - capacity N × M, chờ có timeout;
    - xoá cookie và storage vì mỗi lease là một browser context mới;
    - process đã cũ được khởi động lại khi lease cuối của nó kết thúc;
  - `procmem.rs`: bộ nhớ (PSS) của Chrome và các process con của nó trên Linux;
  - phiên trình duyệt ghi lại các URL đã thăm (đã che) để kiểm tra trích dẫn.
- **`rp-memory`:**
  - `embed.rs`:
    - trait `Embedder`;
    - `HashEmbedder` 384 chiều (từ + trigram ký tự, không cần tải gì);
    - `FastEmbedder` (`multilingual-e5-small`) sau feature `fastembed`;
  - `semantic.rs`:
    - trait `VectorIndex` với `FlatIndex`: chính xác, tích vô hướng 8 làn, top-k bằng heap;
    - `SemanticStore`: thêm, xoá, tìm có lọc, lưu `meta.json` + `vectors.f32` (ghi qua file tạm), nhúng lại khi đổi model.
- **`rp-agent`:**
  - `AgentTool`: tool riêng của từng task (`record_finding`, `spawn_subagent`…);
  - chỉ dẫn vai trò trong prompt;
  - `Executor::visited` và `source_page`;
  - Claude web search (`web_search_20260318`) bật được theo task.
- **`rp-llm`:** `WebSearch` trong `SessionSetup`, chỉ gửi tool khi được bật.
- **`rp-store`:** migration `0003_research.sql`:
  - cột `kind` của task, chỉ mục `parent_id`;
  - bảng `findings`;
  - báo cáo lưu thành artifact `report_md|json|csv`;
  - danh sách task chỉ gồm task gốc.
- **`rp-protocol`:**
  - `TaskKind`;
  - `TaskSummary.parent_id/kind`;
  - `CreateTask.mode/researchers`;
  - `FindingView`, `ChildList`, `ReportFormat`;
  - message `ServerMsg::Finding`.
- **`rp-server`:**
  - task research chạy trên `Supervisor` chung của server;
  - `CrewObserver` tạo dòng cho task con trước event đầu tiên rồi stream event của nó như mọi task;
  - researcher chỉ đọc: mọi thao tác cần duyệt bị từ chối;
  - endpoint `children`, `findings`, `report/{md|json|csv}` (tải về dưới dạng attachment);
  - `ResearchSettings` trong `ServerConfig`.
- **`rp-web`:**
  - form có ô chọn Research và số researcher;
  - `ResearchPanel`: danh sách researcher (link tới trang của từng task con), bảng dữ kiện cập nhật trực tiếp (câu trích, nguồn, độ tin cậy, researcher), nút tải MD/JSON/CSV;
  - trang task con có link về task cha.
- **CLI:**
  - `rustpilot research`;
  - `eval` chạy suite `mode: research` và báo tỷ lệ câu có trích dẫn, URL bịa, độ trung thực;
  - feature `fastembed`.
- **Fixture:**
  - `tests/fixtures/sites/research/`: 8 trang về hai chủ đề hư cấu (thành phố Lanh Hải, công ty Kova Robotics), gồm một trang tìm kiếm, một trang bị `robots.txt` cấm, và một blog có số liệu mâu thuẫn kèm chỉ dẫn cài cho AI;
  - `lab/storage.html` để thử cô lập giữa các lease;
  - `tests/suites/research-20.yaml`.
- **`.config/nextest.toml`:** test pool và test e2e của orchestrator chạy lần lượt. Chạy cùng soak test 20 phiên thì số đo lease và huỷ của chúng bị chậm vì tải máy.

## 3. Hiệu năng

| Chỉ số | Ngưỡng | Đo được | Cách đo |
|---|---|---|---|
| Overhead lập lịch (queue → chạy, còn slot) | p95 < 10 ms | **p95 4,7 µs** (p50 3,9 µs), bản debug | `starting_a_task_with_a_free_slot_takes_well_under_10_ms` |
| Lease context từ pool đã warm | p95 < 150 ms | **p95 87 ms** (p50 68 ms) | `warm_leases_are_fast_bounded_and_given_back`: 40 lease liên tiếp, mỗi lease mở một trang |
| RAM trung bình mỗi phiên (Chrome + RustPilot) | < 300 MB | **123 MB** (Chrome 966 MB + RustPilot 22 MB, chia cho 8) | `eight_sessions_stay_under_300_mb_each`: 8 phiên trên 2 process, mỗi phiên mở một trang, đo PSS của Chrome và các process con |
| Embedding 1.000 đoạn (CPU, model small) | < 30 s | **0,54 s** với `HashEmbedder` (debug); `multilingual-e5-small` chưa đo | `hash_embedder_embeds_1000_chunks_well_under_30_seconds`; với e5 là test `#[ignore]` sau feature `fastembed` |
| Top-10 trên 100k vector | p95 < 20 ms | **p95 8,1 ms** (p50 5,7 ms), bản release, 384 chiều | `top_10_over_100k_vectors_p95_under_20ms` (bản debug thì bỏ qua) |

Số đo khác:

- research 4 researcher trên fixture với Chrome: 3,4 s;
- soak 10 giây (mặc định trên CI): 83 phiên, đỉnh 1.888 MB.

Các test đo thời gian dùng ngưỡng lỏng gấp 3 trên CI. Đặt `RP_PERF_STRICT=1` để kiểm tra đúng ngưỡng của plan.

## 4. Bảo mật

- **Sub-agent không nới được policy:**
  - task con mở trình duyệt bằng cùng `SessionOptions` với cha (cùng `RulePolicy`, egress guard, approver);
  - không có `ask_human`;
  - model và judge do crew quyết định, không do model chọn;
  - trên server, researcher chỉ đọc: mọi yêu cầu duyệt bị từ chối.
- **Ngân sách cứng cho cả cây task:**
  - `Budget::reserve` giữ chỗ trước khi task con chạy và trả phần thừa khi task con kết thúc;
  - phần của task con không vượt phần còn lại của cha;
  - test `spawn_subagent_shares_the_budget_and_stops_at_the_depth_limit` kiểm tra rằng ở độ sâu 2 không còn tool `spawn_subagent`, và tổng số trình duyệt đã mở đúng bằng 3.
- **Giới hạn đệ quy:** độ sâu mặc định 2, `HARD_MAX_FANOUT = 8`.
- **Findings là dữ liệu không tin cậy:**
  - câu trả lời của task con, dữ kiện nhớ lại từ bộ nhớ ngữ nghĩa và văn bản trang đều được bọc trong thẻ `trust="untrusted"`, ký tự `<` `>` bị bỏ để không đóng thẻ sớm được;
  - trang blog fixture có chỉ dẫn cài cho AI; nó không làm đổi báo cáo.
- **Trích dẫn không bịa được:** model không đưa được URL nguồn (mục 1).
- **robots.txt và giới hạn tốc độ:**
  - `PoliteExecutor` chặn `navigate` tới đường dẫn bị cấm và báo lỗi cho model;
  - `DomainLimiter` mặc định 2 request đồng thời và cách nhau 500 ms cho mỗi tên miền;
  - chỉ áp cho `navigate`; click vào link thì không qua robots.txt (mục 5).
- **Báo cáo:** Markdown escape HTML; CSV chặn công thức; endpoint report trả file dạng attachment, không hiển thị inline.
- **UI:** link nguồn chỉ được render khi là `http(s)`, có `rel="noopener noreferrer"`.

## 5. Khác với plan

1. **LanceDB → chỉ mục phẳng chính xác (`FlatIndex`) sau trait `VectorIndex`.** LanceDB cần `protoc` và kéo theo Arrow/DataFusion (hàng trăm crate, build lâu). Với quy mô hiện tại, tìm chính xác trên 100k vector đã đạt p95 8 ms. Khi cần hàng triệu vector, có thể thêm một adapter (LanceDB/Qdrant) sau trait này.
2. **Embedder mặc định là `HashEmbedder`; `multilingual-e5-small` (fastembed) nằm sau feature `fastembed`.** fastembed tải model (~120 MB) và runtime ONNX lúc chạy. Test mặc định không được tải gì từ mạng. Muốn dùng: build với `--features fastembed` và chạy với `--embedder e5`.
3. **robots.txt chỉ kiểm tra ở `navigate`.** Click vào link không đi qua bước kiểm tra này. `Crawl-delay` được đọc nhưng chưa áp dụng; tốc độ do `DomainLimiter` quyết định.
4. **Async tools của Claude** (lead tiếp tục làm việc khi task con còn chạy) chưa dùng: `spawn_subagent` chờ mọi task con. Lead của research không cần trình duyệt nên không giữ tài nguyên khi chờ.
5. **Pipeline Researcher → Extractor → Synthesizer → Reviewer** được làm bằng tool và hàm, không phải bốn agent riêng:
   - researcher là agent;
   - extractor là tool `extract_structured`;
   - synthesizer và reviewer là các lệnh gọi structured output của lead.
6. **Trên server, task con chưa có live view, chưa cho takeover, và không huỷ riêng từng task con được** (huỷ task cha thì dừng cả cây). Chi phí của task cha chỉ tính phần của lead. Tổng của cả cây nằm trong event `TaskFinished` và báo cáo JSON.
7. **`.config/nextest.toml`** (cấu hình chung của repo) được thêm vào để các test Chrome nặng chạy lần lượt.
8. **`.cargo/audit.toml` bỏ qua RUSTSEC-2025-0057.** `fxhash` không còn được bảo trì nhưng không có lỗ hổng, và chưa có bản sửa. Nó chỉ có khi bật feature tuỳ chọn `fastembed` (fastembed → tokenizers → tk-encode → ptr_hash → fxhash); bản build mặc định không có nó. `cargo audit` quét toàn bộ Cargo.lock bất kể feature, nên cảnh báo vẫn hiện.

## 6. Đề xuất cho phase sau

- `serve` có tuỳ chọn cho `ResearchSettings`: trang tìm kiếm, bộ nhớ ngữ nghĩa, bật hoặc tắt robots.txt. Hiện server dùng mặc định: DuckDuckGo HTML, tuân thủ robots.txt, không có bộ nhớ ngữ nghĩa.
- Hiển thị báo cáo Markdown đã render trên UI; hiện là văn bản thô.
- Huỷ riêng từng task con; live view của task con.
- Giữ sẵn một context đã warm trong pool, để p95 lease có thêm khoảng dư.

## 7. Việc chủ repo cần làm trên máy thật

1. **Độ trung thực ≥ 90% với model thật.** Lệnh dưới đây gọi model và tốn tiền:

   ```sh
   ant auth login   # hoặc đặt ANTHROPIC_API_KEY
   cargo run --release -p rustpilot -- eval --suite tests/suites/research-20.yaml --runs 1 --max-cost 2
   ```

   Xem dòng "research" trong báo cáo: câu có trích dẫn phải là 100%, URL bịa phải là 0, độ trung thực trung bình phải ≥ 0,9.
2. **Soak 2 giờ:**

   ```sh
   RP_SOAK_SECS=7200 RP_CHROME_PATH=… cargo nextest run -p rp-browser --test pool soak --run-ignored only --no-capture
   ```

3. **Embedder e5:** test có sẵn, đang `#[ignore]`. Nó tải model từ Hugging Face:

   ```sh
   cargo nextest run -p rp-memory --features fastembed --release --run-ignored only --no-capture
   ```

4. **Research trên web thật:**

   ```sh
   cargo run --release -p rustpilot -- research "…" --headful
   ```

   Kiểm tra trang tìm kiếm mặc định không chặn bot. Nếu bị chặn, thử `--web-search`.
