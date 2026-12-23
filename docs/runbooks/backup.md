# Sao lưu và khôi phục

Thứ cần sao lưu là **database** và **file** (ảnh chụp, báo cáo). NATS chỉ giữ trạng thái tạm của các task đang chạy, nên không cần sao lưu. Mục 4 nói chuyện gì xảy ra khi mất NATS.

| Dữ liệu | Ở đâu | Cách sao lưu |
|---|---|---|
| Task, event, bước, tài khoản, token, audit log | SQLite trong `--data-dir`, hoặc Postgres | `rustpilot db backup` (SQLite); `pg_dump` (Postgres) |
| Ảnh chụp, báo cáo | `--data-dir/artifacts/`, hoặc bucket S3 | Có trong `rustpilot db backup` (khi nằm trên đĩa); versioning hoặc replication của S3 |
| Kho secret (`secrets.vault`) | file do bạn chọn | Chép file; nó đã được mã hoá bằng passphrase |
| `RP_CHECKPOINT_KEY`, passphrase của vault | Secret manager | Giữ trong secret manager, không để chung với bản sao lưu dữ liệu |

## 1. Một máy (SQLite)

Sao lưu được ngay cả khi server đang chạy. Bản sao nhất quán (`VACUUM INTO`):

```sh
rustpilot db backup /backup/rustpilot-$(date +%F) --data-dir rustpilot-data
# Backed up schema 3 to /backup/rustpilot-2026-12-23. …
```

- Thư mục đích không được có sẵn bản sao lưu. Lệnh không ghi đè.
- Bản sao gồm `rustpilot.db` và `artifacts/`. Trace trong `runs/` không được chép: chúng là bản ghi gỡ lỗi, có thể tạo lại từ event.

Khôi phục:

1. Dừng server.
2. Đổi tên thư mục dữ liệu cũ (đừng xoá vội).
3. Dùng thư mục sao lưu làm `--data-dir`, hoặc chép `rustpilot.db` và `artifacts/` vào một thư mục dữ liệu mới.
4. Khởi động server. Task đang chạy lúc sao lưu sẽ hiện là `failed` (`Interrupted`), vì không còn process nào chạy chúng.
5. Kiểm tra:

   ```sh
   rustpilot audit verify --data-dir <thư mục>
   ```

## 2. Postgres

Sao lưu bằng công cụ của Postgres. Ví dụ bản sao logic hằng ngày:

```sh
pg_dump --format=custom --file=rustpilot-$(date +%F).dump "$RP_DATABASE_URL"
```

Postgres dạng dịch vụ (RDS, Cloud SQL…) thì dùng snapshot và point-in-time recovery của dịch vụ.

Khôi phục:

1. Scale server về 0. Worker có thể vẫn chạy; event của chúng chờ trong NATS.
2. Khôi phục vào một database trống:

   ```sh
   pg_restore --clean --if-exists --no-owner --dbname="$RP_DATABASE_URL" rustpilot-2026-12-23.dump
   ```

3. Scale server lên 1. Coordinator theo dõi lại các task chưa kết thúc trong database:
   - Task có event trong NATS nhiều hơn trong database chạy tiếp; event còn thiếu được nhận từ NATS (stream giữ 7 ngày).
   - Task mà NATS không còn trạng thái (event cũ hơn 7 ngày) bị kết thúc với `Interrupted`.
4. Kiểm tra `rustpilot audit verify --database-url "$RP_DATABASE_URL"`.

## 3. S3

Bật versioning trên bucket, hoặc replication sang region khác. Server ghi mỗi object một lần. Nó tự xoá ảnh chụp cũ hơn 30 ngày (sáu giờ kiểm tra một lần), và xoá khi người dùng bấm xoá ảnh của một task. Vì vậy versioning cho phép lấy lại file bị xoá nhầm; đặt lifecycle rule để phiên bản cũ tự hết hạn.

Database chỉ lưu tên object. Khôi phục database về thời điểm T thì file của các task tạo sau T thành file thừa trong bucket (vô hại). File của task trước T vẫn còn, miễn là bucket chưa bị dọn.

## 4. Mất NATS

Mất toàn bộ dữ liệu JetStream (đĩa hỏng, xoá nhầm stream) thì:

- Task **chưa bắt đầu** được coordinator nộp lại khi khởi động. Không mất gì.
- Task **đang chạy** mất checkpoint. Khi coordinator khởi động lại, những task này kết thúc với `Interrupted: the cluster no longer has this task's state`. Chúng không được chạy lại từ đầu, vì có thể lặp lại hành động đã làm (như gửi form). Muốn làm lại thì người dùng tạo task mới.
- Event worker đã gửi nhưng coordinator chưa nhận thì mất. Thường chỉ là vài giây cuối trước sự cố.

Các bước:

1. Dựng lại NATS (cùng `max_payload`, JetStream bật).
2. Khởi động lại server: nó tạo lại stream và bucket.
3. Khởi động lại worker.

## 5. Kiểm tra bản sao lưu

Ít nhất mỗi quý một lần, khôi phục bản sao lưu mới nhất vào một môi trường riêng:

- mở giao diện web, xem một task cũ có đủ bước và ảnh;
- chạy `rustpilot audit verify`.

Test tự động `a_backup_restores_tasks_events_and_files` (`crates/rp-store/tests/store.rs`) kiểm tra đường sao lưu SQLite mỗi lần CI chạy.

## 6. Quay về bản cũ (downgrade schema)

Một bản mới có thể thêm migration. Muốn quay về bản cũ:

1. Sao lưu.
2. Dừng server.
3. Đưa schema về phiên bản của bản cũ:

   ```sh
   rustpilot db downgrade --to 2 --yes --data-dir …   # hoặc --database-url …
   ```

4. Chạy binary cũ.

Dữ liệu trong bảng và cột mà migration mới thêm sẽ mất. Phiên bản schema của từng release ghi trong `CHANGELOG.md`.
