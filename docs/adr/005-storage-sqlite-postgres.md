# ADR-005: Lưu trữ: SQLite trước, PostgreSQL sau

- **Trạng thái:** Đề xuất (chờ chủ repo duyệt)
- **Ngày:** 2026-12-21
- **Liên quan:** IMPLEMENTATION_PLAN.md mục 4.7, 5, Phase 2 và Phase 6

## Bối cảnh

RustPilot cần lưu bốn loại dữ liệu:

- task cùng trạng thái;
- event log của từng task (append-only, ADR-003);
- yêu cầu phê duyệt;
- metadata của artifact (screenshot, file tải về, báo cáo).

Từ Phase 2 tới Phase 5, RustPilot chạy một process trên một máy. Phase 6 chuyển sang phân tán: nhiều worker và một hàng đợi chung.

## Quyết định

- Truy cập CSDL qua **`sqlx`**:
  - query kiểm tra lúc biên dịch;
  - migration nằm trong repo;
  - async trên tokio.
- **Phase 2–5:** dùng SQLite ở chế độ WAL, một file trong thư mục dữ liệu. Không cần server.
- **Phase 6:** dùng PostgreSQL. Lease công việc dùng `SELECT … FOR UPDATE SKIP LOCKED`, hoặc NATS JetStream nếu benchmark cho thấy cần.
- `rp-store` expose trait repository (`TaskStore`, `EventLog`, …). Phần còn lại của hệ thống không phụ thuộc vào loại CSDL.
- **Viết SQL tương thích cả hai hệ:**
  - Không dùng tính năng chỉ có ở một bên khi chưa cần.
  - ID là UUID v7 dạng text hoặc blob.
  - Thời gian lưu theo UTC.
  - JSON lưu dạng text, kiểm tra bằng serde.
- Artifact lưu trên filesystem, theo địa chỉ nội dung (hash). Phase 6 chuyển sang S3/MinIO qua `object_store`. CSDL chỉ giữ metadata và hash.

## Hệ quả

- Test chạy trên SQLite in-memory, nhanh và không cần dịch vụ ngoài. Từ Phase 6, CI có thêm job PostgreSQL chạy cùng bộ test repository.
- `sqlx` cần `DATABASE_URL` hoặc dữ liệu offline (`cargo sqlx prepare`) mới biên dịch được. Commit thư mục `.sqlx/` để CI không cần CSDL.
- SQLite chỉ cho một writer tại một thời điểm. Ở quy mô một máy, điều này đủ cho event log nếu ghi theo batch. Đây là lý do thực sự để chuyển sang PostgreSQL khi phân tán.
