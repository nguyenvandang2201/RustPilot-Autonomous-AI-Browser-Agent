# ADR-004: Frontend bằng Leptos

- **Trạng thái:** Đề xuất (chờ chủ repo duyệt)
- **Ngày:** 2026-12-21
- **Liên quan:** IMPLEMENTATION_PLAN.md mục 4.10, 5, Phase 2

## Bối cảnh

Từ Phase 2, RustPilot có giao diện web để:

- tạo task;
- xem từng bước theo thời gian thực (screenshot hoặc screencast, log hành động);
- duyệt yêu cầu human-in-the-loop;
- xem lại lịch sử.

Server (`rp-server`, axum) đẩy event qua WebSocket. Kiểu dữ liệu của event nằm trong `rp-protocol`.

Có ba phương án:

1. **Leptos** (Rust, WASM, CSR, build bằng `trunk`).
2. **React/Svelte** cùng kiểu TypeScript sinh từ Rust (`ts-rs`).
3. **HTML render phía server** (askama) cùng htmx.

## Quyết định

Chọn **Leptos ở chế độ CSR** (crate `rp-web`), build bằng `trunk`, style bằng Tailwind. Frontend import trực tiếp `rp-protocol`, nên server và client dùng chung một định nghĩa event. Khi đổi protocol mà quên cập nhật một phía, lỗi lộ ra ngay lúc biên dịch.

Lý do:

- Dự án ưu tiên Rust và hạn chế toolchain khác. Leptos không cần Node cho logic; chỉ Tailwind CLI cần Node, và có thể dùng bản standalone.
- Giao diện chủ yếu là bảng, form và luồng event. Không cần hệ sinh thái component lớn.
- Dùng chung kiểu dữ liệu loại bỏ được cả một nhóm bug.

## Hệ quả

- Kích thước WASM cần tối ưu: `opt-level = "z"`, `wasm-opt`, lazy load. Mục tiêu đặt ở Phase 2.
- Số người đóng góp biết Leptos ít hơn React. Nếu đội có thành viên mạnh TypeScript, có thể chuyển sang phương án 2 mà không đổi server, vì protocol là JSON có schema.
- Phase 0 mới chỉ có khung crate `rp-web`, chưa có spike. Phase 2 cần một spike nhỏ (WebSocket cùng danh sách event dài) để kiểm chứng hiệu năng render trước khi làm UI thật.
