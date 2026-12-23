# RustPilot

Agent điều khiển trình duyệt bằng AI, viết bằng Rust. Bạn mô tả việc cần làm bằng lời, RustPilot mở một cửa sổ Chrome riêng, tự đọc trang, bấm, gõ, rồi trả lời.

Phiên bản 1.0 (xem [CHANGELOG.md](CHANGELOG.md)). RustPilot có dòng lệnh và giao diện web, chạy trên một máy hoặc thành cụm nhiều worker (xem [Chạy dạng cụm](#chạy-dạng-cụm)). Agent lập kế hoạch, tự kiểm tra câu trả lời, phục hồi lỗi, nhìn ảnh chụp màn hình và ghi nhớ theo từng trang web. Phase 5 thêm **chế độ research**: nhiều agent đọc nhiều nguồn song song rồi viết một báo cáo mà câu nào cũng có trích dẫn (xem [Research nhiều nguồn](#research-nhiều-nguồn)). Từ Phase 4 có các lớp bảo vệ:

- người duyệt các thao tác hệ trọng;
- người dùng cầm lái trình duyệt khi cần;
- kho secret;
- chặn truy cập mạng nội bộ;
- phòng thủ prompt injection;
- đăng nhập, phân quyền và audit log. Lộ trình nằm trong [IMPLEMENTATION_PLAN.md](IMPLEMENTATION_PLAN.md).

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
cargo run --release -p rustpilot -- user add admin --role admin   # tạo tài khoản đầu tiên (hỏi mật khẩu)
cargo run --release -p rustpilot -- serve      # http://127.0.0.1:7878
```

Trên giao diện web bạn có thể:

- tạo task;
- xem trình duyệt của agent chạy trực tiếp, phần tử sắp được thao tác có khung đỏ;
- đọc timeline từng bước;
- tạm dừng, tiếp tục hoặc huỷ task;
- duyệt hành động nhạy cảm trong hộp duyệt. Hộp duyệt có ảnh chụp khoanh phần tử, lý do, mức rủi ro và đồng hồ đếm ngược. Bạn có thể cho phép, từ chối, sửa giá trị sắp gõ và ghi chú cho agent. Trang **Approvals** gom mọi yêu cầu đang chờ của các task;
- bấm **Take over** để tự điều khiển trình duyệt (chuột, bàn phím, dán chữ), ví dụ khi gặp CAPTCHA, đăng nhập hay 2FA. Agent tạm dừng và đọc lại trang sau khi bạn bấm **Hand back**;
- xem lại task cũ cùng ảnh từng bước.

Dữ liệu nằm trong `rustpilot-data/`, đổi bằng `--data-dir`. Mỗi lần chạy song song tối đa 2 task, đổi bằng `--max-parallel`. API REST có tài liệu tại `/api/docs`. Hướng dẫn phát triển UI ở [crates/rp-web/README.md](crates/rp-web/README.md).

### Tài khoản, quyền và token

Ba vai trò:

- `viewer`: chỉ xem;
- `operator`: thêm quyền tạo task, duyệt, cầm lái;
- `admin`: thêm quyền xem audit log và quản lý token của người khác.

Đăng nhập trên web dùng cookie phiên (HttpOnly, SameSite=Strict, có token chống CSRF, hết hạn sau 12 giờ). Script gọi API bằng token: `Authorization: Bearer rpt_…`.

```sh
rustpilot user add an --role operator      # thêm tài khoản; user list | passwd | role | remove
rustpilot token create an --name ci        # in token một lần duy nhất; token list | revoke <id>
rustpilot audit verify                     # kiểm tra audit log chưa bị sửa
rustpilot audit export > audit.csv         # hoặc tải /api/v1/audit.csv (admin)
```

Đăng nhập sai bị giới hạn 10 lần mỗi phút theo IP và theo tài khoản; API giới hạn 50 request/giây cho mỗi IP. `--no-auth` bỏ đăng nhập khi phát triển và chỉ dùng được trên `127.0.0.1`.

Mặc định server chỉ nghe ở `127.0.0.1`. Muốn máy khác truy cập thì thêm `--allow-remote` cùng một trong hai cách:

- HTTPS trực tiếp: `--tls-cert cert.pem --tls-key key.pem`;
- reverse proxy lo phần HTTPS: `--trust-proxy`, để lấy IP từ `X-Forwarded-For` và đặt cookie `Secure`.

### Secret

Agent gõ mật khẩu mà không bao giờ thấy nó: model chỉ viết `{{secret:TÊN}}`, RustPilot thay giá trị lúc gõ. Mỗi secret chỉ gõ được trên những tên miền bạn gắn cho nó. Giá trị bị che trong mọi kết quả trả về model, trong transcript, event và log.

```sh
export RP_VAULT_PASSPHRASE=…                          # hoặc để lệnh hỏi
rustpilot secret set github --domain github.com       # hỏi giá trị, không nhận qua tham số
rustpilot secret list                                 # chỉ tên và tên miền
rustpilot serve --vault rustpilot-data/secrets.vault  # run cũng có --vault
```

Kho được mã hoá bằng ChaCha20-Poly1305, khoá suy ra từ passphrase bằng Argon2id.

## Research nhiều nguồn

```sh
cargo run --release -p rustpilot -- research "Dân số và diện tích của Đà Nẵng năm 2025?" --format md
```

RustPilot tách câu hỏi thành tối đa 4 câu hỏi con. Mỗi câu hỏi con giao cho một "researcher" chạy song song, mỗi researcher có trình duyệt riêng. Researcher tìm kiếm, đọc trang và ghi lại từng dữ kiện kèm **câu trích nguyên văn từ trang đã mở**; dữ kiện có câu trích không nằm trên trang thì bị từ chối. Sau đó RustPilot gộp các dữ kiện trùng nhau, đánh dấu chỗ các nguồn mâu thuẫn, xếp hạng độ tin cậy, rồi viết báo cáo. Mỗi câu của báo cáo trích dẫn `[n]`, và mọi URL được trích dẫn đều phải nằm trong lịch sử truy cập của lần chạy. Báo cáo ghi vào `runs/<mã>/report.{md,json,csv}`.

| Tuỳ chọn | Ý nghĩa |
|---|---|
| `--researchers <n>` | Số researcher chạy cùng lúc (1–8, mặc định 4) |
| `--search-url <url có {q}>` | Trang tìm kiếm (mặc định DuckDuckGo HTML) |
| `--web-search` | Dùng thêm công cụ web search phía server của Claude |
| `--max-cost`, `--max-steps` | Ngân sách **cho cả cây task** (lead và mọi researcher) |
| `--format md\|json\|csv`, `--out <file>` | Định dạng in ra và file ghi thêm |
| `--no-review` | Bỏ bước model kiểm tra từng câu của báo cáo với nguồn |
| `--semantic-dir <thư mục>`, `--embedder hash\|e5` | Bộ nhớ ngữ nghĩa: dữ kiện của các lần research trước được nhớ lại cho câu hỏi gần giống. `e5` (multilingual-e5-small) cần build với `--features fastembed` |

Researcher chỉ đọc: thao tác nào cần duyệt đều bị từ chối. RustPilot tuân thủ `robots.txt` và giới hạn tốc độ theo tên miền. Researcher không được nới policy của task cha, cả cây task có ngân sách cứng, và độ sâu tối đa là 2: researcher có thể giao việc cho sub-agent bằng `spawn_subagent`, nhưng sub-agent đó không được giao việc tiếp nữa.

Trên giao diện web, chọn **Research** trong form New task. Trang của task hiện danh sách researcher (mỗi researcher là một task con, xem được từng bước), bảng dữ kiện cập nhật trực tiếp kèm câu trích và nguồn, và các nút tải báo cáo MD/JSON/CSV. API: `POST /api/v1/tasks` với `"mode": "research"`, `GET /api/v1/tasks/{id}/children`, `GET /api/v1/tasks/{id}/findings`, `GET /api/v1/tasks/{id}/report/{md|json|csv}`.

Bộ 20 câu hỏi có đáp án tham chiếu trên site mẫu: `rustpilot eval --suite tests/suites/research-20.yaml` (gọi model thật). Báo cáo eval có thêm tỷ lệ câu có trích dẫn, số URL bịa và độ trung thực.

### Chạy trong Docker

Xem [deploy/docker/README.md](deploy/docker/README.md): image chạy bằng user thường, giữ sandbox của Chrome, filesystem chỉ đọc.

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

## Chạy dạng cụm

Khi một máy không đủ, tách thành hai vai trò:

- `rustpilot serve --nats nats://…`: API, giao diện web, điều phối;
- nhiều `rp-worker`: mỗi worker chạy agent và Chromium.

Hai vai trò nói chuyện qua NATS JetStream; dữ liệu nằm trong Postgres và S3.

- Worker chết thì task chạy tiếp trên worker khác từ checkpoint của bước cuối.
- Nâng cấp từng worker một (drain) không làm dừng task.

```sh
export RP_CHECKPOINT_KEY=$(head -c32 /dev/urandom | base64) ANTHROPIC_API_KEY=…
docker compose -f deploy/docker/compose.cluster.yaml up -d --build --scale worker=2
```

Trên Kubernetes dùng Helm chart `deploy/helm/rustpilot`:

- autoscale worker theo hàng đợi (KEDA);
- NetworkPolicy;
- giám sát Prometheus.

Cài đặt, nâng cấp, sao lưu và xử lý sự cố: [docs/runbooks/](docs/runbooks/README.md). Dashboard và cảnh báo: [deploy/observability/](deploy/observability/README.md).

Sao lưu database trên một máy, kể cả khi server đang chạy:

```sh
cargo run -p rustpilot -- db backup /backup/rustpilot-$(date +%F) --data-dir rustpilot-data
```

## An toàn

- Mỗi lần chạy dùng một profile Chrome tạm, không đụng tới cookie của bạn, và xoá khi xong.
- Trước khi thanh toán, đặt hàng, xoá tài khoản, chuyển tiền, đổi email, gửi form sang trang khác, nhập mật khẩu hay số thẻ, hoặc tải chương trình về, RustPilot dừng lại hỏi: trên terminal với `run`, trên giao diện web với `serve`. Không có ai trả lời (không có terminal, hoặc trên web quá 5 phút) thì coi như từ chối. Mọi quyết định được ghi vào audit log.
- Quy tắc nằm trong `config/policies/`. Có 4 profile: `default`, `strict`, `research`, `trusted-site`. Chọn bằng `--policy`.
- Địa chỉ nội bộ (`localhost`, `10.x`, `169.254.x`…), `file:` và `javascript:` bị chặn. Việc kiểm tra áp dụng cho thao tác navigate và cho mọi request của trang (ảnh, script, `fetch`), kể cả sau redirect hoặc khi DNS của một tên miền trỏ về IP nội bộ.
- Khi trang có chữ giống chỉ dẫn gửi cho agent ("ignore previous instructions", chữ ẩn, thẻ hệ thống giả…), RustPilot báo cho model rằng đó là dữ liệu không tin cậy, và bắt buộc phải duyệt thao tác tiếp theo. Chữ bị giấu khỏi người xem (trong suốt, cỡ 1 px, nằm ngoài màn hình) bị bỏ khỏi văn bản đưa cho model.
- File tải về nằm trong thư mục cách ly của lần chạy, không bao giờ được mở. File chạy được (`.exe`, `.msi`, `.sh`…) bị chặn, file lớn hơn 100 MB bị huỷ và xoá.
- Mỗi lần chạy lưu nhật ký vào `runs/<mã>/`: `events.jsonl`, `transcript.json` và ảnh từng bước. Mật khẩu và key được che, nhưng **ảnh chụp vẫn chứa nội dung trang**; thư mục này không được commit.
- Log của thư viện CDP luôn bị giới hạn ở mức `info`, kể cả khi đặt `RUST_LOG=trace`, vì ở mức debug và trace nó ghi nguyên văn mọi lệnh gửi Chrome, gồm cả chữ đã gõ. `RP_LOG_CDP=1` bỏ giới hạn này để gỡ lỗi; chỉ dùng khi không có secret.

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
