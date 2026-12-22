# RustPilot

Agent điều khiển trình duyệt bằng AI, viết bằng Rust. Bạn mô tả việc cần làm bằng lời, RustPilot mở một cửa sổ Chrome riêng, tự đọc trang, bấm, gõ, rồi trả lời.

Dự án đang ở Phase 2: dòng lệnh và giao diện web, một agent cho mỗi task. Lộ trình nằm trong [IMPLEMENTATION_PLAN.md](IMPLEMENTATION_PLAN.md).

## Cài đặt

Cần có Rust (phiên bản ghim trong `rust-toolchain.toml`, rustup tự tải) và Chrome hoặc Chromium.

```sh
cargo build --release -p rustpilot
ant auth login                      # hoặc đặt biến môi trường ANTHROPIC_API_KEY
cargo run -p rustpilot -- doctor    # kiểm tra Chrome, credential, quyền ghi
```

Nếu Chrome không nằm ở chỗ mặc định, đặt `RP_CHROME_PATH=/đường/dẫn/chrome`.

## Chạy một việc

```sh
cargo run --release -p rustpilot -- run "Cuốn Sapiens giá bao nhiêu?" \
  --start-url https://books.toscrape.com --headful
```

| Tuỳ chọn | Ý nghĩa |
|---|---|
| `--headful` | Hiện cửa sổ Chrome |
| `--max-steps`, `--timeout`, `--max-cost` | Giới hạn số bước, thời gian (giây) và chi phí (USD) |
| `--policy <tên hoặc file>` | Chính sách an toàn; mặc định là `config/policies/default.toml` |
| `--model-profile <tên>` | Model trong `config/llm.toml`: `claude` (mặc định) hoặc `local` |
| `--record <file>`, `--replay <file>` | Ghi lại câu trả lời của model, hoặc chạy lại mà không gọi model |
| `-v` | In phần tóm tắt suy nghĩ của model |

Mã thoát: 0 khi hoàn thành, 2 khi agent không hoàn thành, 1 khi có lỗi khác.

## Giao diện web

```sh
rustup target add wasm32-unknown-unknown
cargo install trunk --locked
(cd crates/rp-web && trunk build --release)    # build UI một lần
cargo run --release -p rustpilot -- serve      # http://127.0.0.1:7878
```

Trên giao diện web bạn có thể:

- tạo task;
- xem trình duyệt của agent chạy trực tiếp, phần tử sắp được thao tác có khung đỏ;
- đọc timeline từng bước;
- tạm dừng, tiếp tục hoặc huỷ task;
- cho phép hoặc từ chối hành động nhạy cảm;
- xem lại task cũ cùng ảnh từng bước.

Dữ liệu nằm trong `rustpilot-data/`, đổi bằng `--data-dir`. Mỗi lần chạy song song tối đa 2 task, đổi bằng `--max-parallel`. API REST có tài liệu tại `/api/docs`. Hướng dẫn phát triển UI ở [crates/rp-web/README.md](crates/rp-web/README.md).

Server chưa có đăng nhập (sẽ có ở Phase 4), nên chỉ nghe ở `127.0.0.1`. Muốn nghe ở địa chỉ khác phải thêm `--allow-remote`. Khi đó ai kết nối được tới server cũng điều khiển được trình duyệt.

## An toàn

- Mỗi lần chạy dùng một profile Chrome tạm, không đụng tới cookie của bạn, và xoá khi xong.
- Trước khi thanh toán, đặt hàng, xoá, gửi hoặc nhập mật khẩu, RustPilot dừng lại hỏi: trên terminal với `run`, trên giao diện web với `serve`. Không có ai trả lời (không có terminal, hoặc trên web quá 5 phút) thì coi như từ chối.
- Địa chỉ nội bộ (`localhost`, `10.x`, `169.254.x`…) bị chặn.
- Mỗi lần chạy lưu nhật ký vào `runs/<mã>/`: `events.jsonl`, `transcript.json` và ảnh từng bước. Mật khẩu và key được che, nhưng **ảnh chụp vẫn chứa nội dung trang**; thư mục này không được commit.

## Đo tỷ lệ thành công

```sh
cargo run --release -p rustpilot -- eval --suite tests/suites/fixtures.yaml --repeat 3   # site mẫu, chạy tại máy
cargo run --release -p rustpilot -- eval --suite tests/suites/real-10.yaml --repeat 3    # site thật
```

Cả hai lệnh đều gọi model và tốn tiền; `--max-cost` là giới hạn cho mỗi task (mặc định 1 USD).

## Phát triển

Quy tắc làm việc và lệnh test nằm trong [CLAUDE.md](CLAUDE.md); quyết định kiến trúc ở [docs/adr/](docs/adr/); số đo ở [docs/reports/](docs/reports/).
