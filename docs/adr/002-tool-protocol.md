# ADR-002: Giao thức công cụ (browser toolset và tool generic)

- **Trạng thái:** Đề xuất (chờ chủ repo duyệt)
- **Ngày:** 2026-12-21
- **Liên quan:** IMPLEMENTATION_PLAN.md mục 4.6, 7.2; `spikes/llm`

## Bối cảnh

Agent cần một cách để model ra lệnh cho trình duyệt. Có hai lựa chọn:

- **Browser toolset của Claude** (`browser_toolset_20260801`): Anthropic định nghĩa sẵn khoảng 31 member. Chúng gồm `navigate`, `read_page`, `find`, `left_click`, `type`, `key`, `form_input`, `scroll`, `screenshot`, `get_page_text`, quản lý tab, v.v. Phần tử được tham chiếu bằng `[ref_N]`. Toolset có hợp đồng chặt về `tool_result`.
- **Tool tự định nghĩa** bằng JSON Schema: dùng được với mọi model, kể cả model không phải Claude.

## Quyết định

Một executor duy nhất cho hai adapter:

1. **`ClaudeBrowserToolset`** (mặc định với Claude):
   - Khai báo `{"type": "browser_toolset_20260801"}`; executor tuân thủ hợp đồng của toolset.
   - Mỗi `tool_result` echo `toolset_name: "browser"`. SDK `anthropic` tự làm việc này qua `call.result()`/`error_result()`.
   - Tối đa một block `browser_state` mỗi kết quả; trong đó đúng một tab `active`; không đính kèm `browser_state` vào kết quả lỗi.
   - Chạy các lệnh trong một batch tuần tự. Gặp lỗi đầu tiên thì dừng và trả cho mỗi lệnh còn lại một kết quả lỗi với đúng chuỗi `Not executed: an earlier action in this turn failed.`
   - `navigate` chỉ nhận `http`/`https`, cùng các từ khoá `back`/`forward`/`reload`. URL thiếu scheme được thêm `https://`. Policy (`rp-policy`) kiểm tra lại URL trước khi gửi xuống CDP.
   - Screenshot gửi đúng kích thước viewport 1280×800 (1.334 token ảnh). API không tự thu nhỏ ảnh của toolset.
2. **`GenericTools`** (model khác): cùng tên và tham số, schema sinh từ struct Rust bằng `schemars`.

Ngữ nghĩa hành động được chuẩn hoá trong `rp-core` (enum `BrowserAction`, plan mục 7.2). Hai adapter chỉ chuyển đổi định dạng.

## Bằng chứng từ spike

`spikes/llm` dùng SDK `anthropic` 0.3.0 cùng mock HTTP của SDK, chạy 4 lượt có streaming:

- **Lượt 1:** `navigate` và `read_page`.
- **Lượt 2:** click vào ref cũ nên bị lỗi; lệnh `read_page` phía sau bị bỏ qua đúng quy tắc dừng.
- **Lượt 3:** click đúng ref.
- **Lượt 4:** model trả câu trả lời cuối.

Hàm `verify` đối chiếu từng request body với hợp đồng: model, toolset, không có `temperature`/`tool_choice`, `fallbacks: "default"` kèm beta header, `stream: true`, `toolset_name`, quy tắc `browser_state`, quy tắc dừng, và lịch sử chỉ nối thêm. Kiểm tra với API thật (`--live`) chưa chạy vì cần credential; xem báo cáo Phase 0.

## Hệ quả

- Ref `ref_N` phải ổn định cho tới khi tab navigate (plan mục 4.5). Ref cũ phải trả lỗi rõ ràng để model tự sửa, như lượt 2 của spike.
- Không ép `tool_choice` (Opus 5.5 trả 400). Nếu model trả text mà không gọi tool, harness coi đó là câu trả lời cuối và chuyển qua judge.
- Khi Anthropic ra phiên bản toolset mới, chỉ adapter thứ nhất phải đổi.
