# RustPilot

Agent điều khiển trình duyệt bằng AI, viết bằng Rust. Bạn mô tả việc cần làm bằng lời, RustPilot mở một cửa sổ Chrome riêng, tự đọc trang, bấm, gõ, rồi trả lời.

Dự án đang ở Phase 3: dòng lệnh và giao diện web, một agent cho mỗi task, có lập kế hoạch, tự kiểm tra câu trả lời, phục hồi lỗi, nhìn ảnh chụp màn hình và ghi nhớ theo từng trang web. Lộ trình nằm trong [IMPLEMENTATION_PLAN.md](IMPLEMENTATION_PLAN.md).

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
| `--vision auto\|always\|never` | Ảnh chụp màn hình: khi model cần (mặc định), sau mỗi thao tác, hoặc không bao giờ |
| `--no-set-of-mark` | Không vẽ khung đánh số lên ảnh chụp (khung số N là `ref_N`) |
| `--no-plan` | Không gọi planner trước khi làm; agent tự lập kế hoạch bằng `update_plan` |
| `--no-llm-find` | `find` tìm theo từ khoá thay vì hỏi model |
| `--memory-file <file>`, `--no-memory` | File ghi nhớ theo trang web (mặc định `memory/site-hints.json`), hoặc tắt hẳn |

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

### Ghi nhớ theo trang web

Sau mỗi task thành công, RustPilot ghi lại vài mẹo ngắn về trang web đó (tìm kiếm ở đâu, form hoạt động thế nào) và đưa vào đầu task sau trên cùng tên miền. Mẹo nào giúp task thành công thì được tin hơn, mẹo nào đi kèm thất bại thì bị hạ dần rồi xoá; mẹo hết hạn sau 30 ngày. Mẹo lấy từ nội dung web nên luôn được đánh dấu là dữ liệu không tin cậy, không bao giờ thành chỉ dẫn.

```sh
cargo run -p rustpilot -- memory list               # xem mẹo theo tên miền
cargo run -p rustpilot -- memory forget shop.vn     # xoá mọi mẹo của một tên miền
cargo run -p rustpilot -- memory purge              # xoá mẹo đã hết hạn
```

### Dọn ảnh chụp

```sh
cargo run -p rustpilot -- gc --keep-days 30         # xoá ảnh trong runs/ cũ hơn 30 ngày
cargo run -p rustpilot -- gc --task <mã task>       # xoá ảnh của một task ngay
```

`serve` tự xoá ảnh cũ hơn 30 ngày (kiểm tra 6 giờ một lần). Qua API, `DELETE /api/v1/tasks/{id}/screenshots` xoá ảnh của một task.

## An toàn

- Mỗi lần chạy dùng một profile Chrome tạm, không đụng tới cookie của bạn, và xoá khi xong.
- Trước khi thanh toán, đặt hàng, xoá, gửi hoặc nhập mật khẩu, RustPilot dừng lại hỏi: trên terminal với `run`, trên giao diện web với `serve`. Không có ai trả lời (không có terminal, hoặc trên web quá 5 phút) thì coi như từ chối.
- Địa chỉ nội bộ (`localhost`, `10.x`, `169.254.x`…) bị chặn.
- File tải về nằm trong thư mục cách ly của lần chạy, không bao giờ được mở. File chạy được (`.exe`, `.msi`, `.sh`…) bị chặn, file lớn hơn 100 MB bị huỷ và xoá.
- Mỗi lần chạy lưu nhật ký vào `runs/<mã>/`: `events.jsonl`, `transcript.json` và ảnh từng bước. Mật khẩu và key được che, nhưng **ảnh chụp vẫn chứa nội dung trang**; thư mục này không được commit.

## Đo tỷ lệ thành công

```sh
cargo run --release -p rustpilot -- eval --suite tests/suites/fixtures.yaml --runs 3   # 44 task trên site mẫu, chạy tại máy
cargo run --release -p rustpilot -- eval --suite tests/suites/real-50.yaml --runs 3    # 50 task trên site thật
```

Cả hai lệnh đều gọi model và tốn tiền; `--max-cost` là giới hạn cho mỗi task (mặc định 1 USD). Báo cáo ghi vào `runs/eval-<suite>-<mã>.json` và `.md`: tỷ lệ thành công kèm khoảng tin cậy 95% (Wilson), tỷ lệ của từng lần chạy, số bước, token, tỷ lệ đọc cache, chi phí trên mỗi task hoàn thành, phần chi phí của bước kiểm tra, tỷ lệ phục hồi lỗi và phân loại lý do thất bại. Khi so hai cấu hình, chạy mỗi bên ít nhất 3 lần và so khoảng tin cậy, đừng so một lần chạy.

## Thành phần bên thứ ba

Ảnh chụp màn hình được mã hoá JPEG bằng crate `jpeg-encoder`. This software is based in part on the work of the Independent JPEG Group.

## Phát triển

Quy tắc làm việc và lệnh test nằm trong [CLAUDE.md](CLAUDE.md); quyết định kiến trúc ở [docs/adr/](docs/adr/); số đo ở [docs/reports/](docs/reports/).
