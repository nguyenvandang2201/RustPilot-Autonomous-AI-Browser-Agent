# Changelog

Định dạng theo [Keep a Changelog](https://keepachangelog.com/vi/1.1.0/). Phiên bản theo [Semantic Versioning](https://semver.org/lang/vi/).

Mỗi bản phát hành ghi ba phiên bản kỹ thuật. Khi nâng cấp, kiểm tra ba số này (xem `docs/runbooks/upgrade.md`):

- **schema**: migration cuối của database. Quay về bản cũ thì dùng `rustpilot db downgrade --to <schema>`.
- **wire**: định dạng tin nhắn giữa server và worker qua NATS.
- **checkpoint**: định dạng checkpoint (`CHECKPOINT_VERSION`).

## [Unreleased]

## [1.0.0] - 2026-12-23

schema 3 · wire 1 · checkpoint 1

Bản phát hành đầu tiên. Gồm mọi thứ của Phase 0–5 (mục "Trước 1.0" bên dưới), cộng với phần chạy dạng cụm và vận hành của Phase 6.

### Thêm

- **Chế độ cụm.**
  - `rustpilot serve --nats …` làm API, giao diện web và coordinator.
  - Binary `rp-worker` chạy agent và Chromium.
  - Hai bên nói chuyện qua NATS JetStream:
    - hàng đợi job (work queue);
    - stream event;
    - KV cho trạng thái điều khiển, lease và heartbeat của worker;
    - object store cho checkpoint;
    - request/reply cho phê duyệt hành động;
    - live view.
  - `--namespace` tách nhiều môi trường trên một NATS.
  - Xác thực NATS bằng credentials (JWT + NKey) hoặc NKey seed; TLS và mutual TLS.
- **Chịu lỗi.**
  - Checkpoint sau mỗi bước, mã hoá ChaCha20-Poly1305 bằng `RP_CHECKPOINT_KEY`. Checkpoint gồm hội thoại với model, kế hoạch, bộ nhớ làm việc, URL các tab, cookie và localStorage.
  - Worker chết thì task được worker khác chạy tiếp từ checkpoint. Hành động đang dở được báo cho model là "có thể đã hoặc chưa có hiệu lực". Phê duyệt không được lưu: hành động đề xuất lại phải được duyệt lại.
  - Lease 30 giây giữ mỗi task trên đúng một worker.
  - Drain khi nhận SIGTERM: thôi nhận job, cho task đang chạy thời gian kết thúc, chuyển phần còn lại sang worker khác.
  - Coordinator khởi động lại thì theo dõi tiếp mọi task chưa kết thúc.
  - Yêu cầu phê duyệt gửi trong lúc không có coordinator được gửi lại cho đến khi có.
- **Postgres và S3.**
  - `--database-url postgres://…` (`RP_DATABASE_URL`); SQLite vẫn là mặc định.
  - Migration lên và xuống cho cả hai loại database.
  - `--s3-bucket` lưu ảnh chụp và báo cáo lên S3 hoặc server tương thích S3 (chữ ký SigV4).
- **Quan sát.**
  - Trace OpenTelemetry (OTLP/HTTP), xuyên server → hàng đợi → worker → lượt gọi model → lệnh trình duyệt.
  - Metrics mới: task kết thúc theo trạng thái, số bước, thời gian task, token theo loại (để tính tỷ lệ cache), chi phí, độ trễ event worker → server, hàng đợi, worker và slot, RAM và số process con của mỗi worker.
  - Dashboard Grafana và luật cảnh báo Prometheus có test, trong `deploy/observability/`.
- **Triển khai.**
  - Image `rustpilot-server` (không có trình duyệt) và `rustpilot-worker` (Chromium, user không phải root, sandbox của Chrome bật).
  - `deploy/docker/compose.cluster.yaml`.
  - Helm chart `deploy/helm/rustpilot`:
    - autoscale worker theo hàng đợi (KEDA);
    - NetworkPolicy: worker không vào được mạng nội bộ của cụm;
    - PodDisruptionBudget;
    - ServiceMonitor, PodMonitor và PrometheusRule (tuỳ chọn).
  - Workflow phát hành:
    - image đẩy lên ghcr.io, quét bằng Trivy, ký keyless bằng cosign, kèm SBOM và provenance;
    - chart đẩy lên registry OCI.
- **Chi phí.** Trong `config/llm.toml`, theo từng vai trò:
  - `cache_ttl = "1h"` cho prompt cache một giờ;
  - `speed = "fast"` cho fast mode.

  Giá tương ứng được tính trong chi phí của task.
- **Lệnh mới.**
  - `rustpilot db backup <thư mục>`: bản sao nhất quán của SQLite và file, chạy được khi server đang chạy.
  - `rustpilot db downgrade --to <schema>`.
- **Runbook** trong `docs/runbooks/`: cài đặt cụm, nâng cấp, sao lưu và khôi phục, xử lý sự cố.

### Thay đổi

- Agent lưu checkpoint ngay sau lượt gọi model đầu tiên (bước 0), nên task bị chuyển worker trước bước 1 không bắt đầu lại từ đầu.
- Worker bỏ qua ảnh chụp lớn hơn `max_payload` của NATS và ghi cảnh báo, thay vì chặn event của task.

### Giới hạn đã biết

- Một coordinator cho mỗi cụm.
- Chưa có task research và takeover ở chế độ cụm.
- Worker không dùng site hints.

## Trước 1.0

Các phase phát triển, chưa phát hành riêng. Chi tiết trong `docs/reports/`.

- **Phase 5:** research đa nguồn có trích dẫn đã kiểm tra; supervisor với quota và cây task; browser pool; bộ nhớ ngữ nghĩa.
- **Phase 4:** human-in-the-loop (phê duyệt, takeover); policy engine; chặn SSRF và egress; kho secret; tài khoản, vai trò, API token; audit log có chuỗi hash.
- **Phase 3:** vision, judge tự đánh giá, phục hồi lỗi, phát hiện vòng lặp, site hints.
- **Phase 2:** giao diện web (Leptos), API REST và WebSocket, live view, lịch sử trong SQLite.
- **Phase 1:** agent một trình duyệt trên CLI (`rustpilot run`, `rustpilot eval`).
- **Phase 0:** workspace, CI, spike CDP và LLM, ADR, `rustpilot doctor`.

[Unreleased]: https://github.com/nguyenvandang2201/RustPilot-Autonomous-AI-Browser-Agent/compare/v1.0.0...HEAD
[1.0.0]: https://github.com/nguyenvandang2201/RustPilot-Autonomous-AI-Browser-Agent/releases/tag/v1.0.0
