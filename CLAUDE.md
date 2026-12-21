# RustPilot: quy tắc làm việc

Đọc `IMPLEMENTATION_PLAN.md` trước khi bắt đầu một task. Các quyết định kiến trúc đã chốt nằm trong `docs/adr/`.

## Ngôn ngữ và lint

- Rust 1.100.1 (ghim trong `rust-toolchain.toml`), tối thiểu 1.94.1, edition 2024.
- Lint dùng chung khai báo ở `[workspace.lints]`. Mọi crate mới phải có `[lints] workspace = true`:
  - `unsafe_code` bị `forbid`.
  - `unwrap`/`expect`/`dbg!` bị `deny`; được phép trong test (`clippy.toml`).
- Crate thư viện trả lỗi bằng `thiserror`; binary và spike dùng `anyhow`.
- Dependency khai báo ở `[workspace.dependencies]` của `Cargo.toml` gốc, crate con dùng `foo.workspace = true`. Chỉ thêm vào workspace khi có crate dùng thật (cargo cảnh báo entry không dùng).

## Trước mỗi commit

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace
```

Test cần Chrome thật được đánh `#[ignore = "requires Chrome ..."]` và chạy bằng:

```sh
RP_CHROME_PATH=/đường/dẫn/chrome RP_CHROME_NO_SANDBOX=1 cargo nextest run --workspace --run-ignored only
```

(`RP_CHROME_NO_SANDBOX=1` chỉ dùng khi chạy bằng root hoặc trên CI.)

## Nhánh và PR

- Mỗi task làm trên nhánh `task/<mã-task>`, mở một PR vào `main`.
- Mỗi task chỉ sửa các thư mục trong phạm vi của nó. Cần sửa chỗ khác thì không tự sửa mà ghi đề xuất vào mô tả PR.
- Bám theo `IMPLEMENTATION_PLAN.md`. Muốn làm khác thiết kế trong đó thì dừng lại và ghi lý do vào PR.
- Dừng và ghi lý do vào PR nếu:
  - test hoặc clippy vẫn đỏ sau vài lần sửa;
  - cần API key;
  - cần chạy trên website thật.
- Mô tả PR gồm ba phần:
  - tóm tắt;
  - danh sách tiêu chí nghiệm thu đạt và chưa đạt;
  - việc chủ repo cần làm trên máy thật.

## Bảo mật

- Không bao giờ commit API key, file `.env`, credential hay dữ liệu cá nhân.
- Credential Claude chỉ lấy từ `ant auth login` (profile trong `~/.config/anthropic/`) hoặc biến môi trường `ANTHROPIC_API_KEY`. Không in giá trị credential ra log.
- Test mặc định dùng mock: `anthropic` feature `test-util` cho LLM, fixture site local cho trình duyệt. Không gọi API thật hay website thật trong test chạy mặc định.
- Mỗi lần khởi động Chrome dùng một profile tạm riêng và xoá khi kết thúc (xem `spikes/cdp/src/main.rs`, `Session`).

## Ràng buộc Claude API (chi tiết ở mục 4.6 của plan)

- Model mặc định `claude-opus-5-5`; chỉnh chi phí bằng `output_config.effort`, không tắt thinking.
- Không gửi `temperature`/`top_p`/`top_k`, không ép `tool_choice` `any`/`tool` (đều trả 400).
- Lịch sử hội thoại chỉ được nối thêm (append-only, ADR-003).
- Luôn bật `fallbacks: "default"` với beta `server-side-fallback-2026-07-01`.
- Gọi model bằng streaming.

## Cấu trúc

- `crates/`: thư viện `rp-*`. Hiện chỉ có khung; xem mục 6 của plan để biết phase nào điền crate nào.
- `bins/rustpilot`: CLI (`rustpilot doctor`).
- `spikes/`: chương trình thử nghiệm của Phase 0, không phải code sản phẩm. Xem `spikes/README.md`.
- `docs/adr/`: quyết định kiến trúc. `docs/reports/`: báo cáo đo đạc.
