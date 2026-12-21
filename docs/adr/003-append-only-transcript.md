# ADR-003: Transcript chỉ nối thêm (append-only)

- **Trạng thái:** Đề xuất (chờ chủ repo duyệt)
- **Ngày:** 2026-12-21
- **Liên quan:** IMPLEMENTATION_PLAN.md mục 4.6 (Quản lý context), 4.7, 4.8

## Bối cảnh

Một task của agent có thể kéo dài hàng chục tới hàng trăm lượt. Cách quen thuộc để giữ context gọn là sửa lại lịch sử: xoá observation cũ, rút gọn tool result, chèn gợi ý vào system prompt. Trên các model hiện tại, cách này gây hại:

- **Preserved thinking.** Thinking block của Claude Opus 5.5 gắn với model và với chính cuộc hội thoại đã sinh ra nó. Nếu tiền tố hội thoại bị sửa, API có thể bỏ thinking block hoặc trả 400.
- **Prompt caching.** Cache khớp theo tiền tố. Sửa một byte ở giữa làm mất cache của toàn bộ phần sau, làm tăng chi phí và độ trễ.

## Quyết định

Lịch sử gửi lên model **chỉ được nối thêm**. Mỗi request mới phải chứa nguyên vẹn request trước làm tiền tố, và response của model được nối lại nguyên văn: cả `content` gồm thinking, tool_use, và các block compaction hay fallback nếu có. Không chỉ nối phần text.

Các nhu cầu thường dẫn tới việc sửa lịch sử được xử lý như sau:

| Nhu cầu | Cách làm |
|---|---|
| Dọn observation cũ | Context editing phía server (`clear_tool_uses_20250919`) |
| Task rất dài | Compaction phía server |
| Gợi ý "bạn đang lặp lại", kết quả phê duyệt, phản hồi của judge | Message `role: "system"` nối giữa hội thoại; không sửa `system` ở đầu |
| Lượt bị refusal rồi fallback | Bỏ phần nội dung trước block `fallback` của **response vừa nhận**, trước khi nối nó vào lịch sử. Lịch sử đã gửi trước đó không bị đụng tới. |

`rp-agent` lưu transcript dưới dạng event log. `rp-store` (Phase 2) ghi log này mà không cho cập nhật hay xoá dòng.

## Bằng chứng từ spike

`spikes/llm` kiểm tra mọi cặp request liên tiếp: request sau phải dài hơn và có request trước làm tiền tố (`verify`, phần "history is append-only"). Hàm `drop_refused_attempt` minh hoạ cách xử lý fallback ở bảng trên.

## Hệ quả

- Sau mỗi bản sửa harness, theo dõi `usage.cache_read_input_tokens` như một metric bắt buộc. Metric này về 0 là dấu hiệu tiền tố đã bị sửa.
- Thay system prompt hay bộ tool giữa phiên thì phải mở phiên mới.
- Tool result lớn phải được cắt từ lúc sinh ra (perception có ngân sách ký tự), vì sau đó không sửa được nữa.
