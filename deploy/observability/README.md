# Giám sát RustPilot

| File | Dùng để |
|---|---|
| `grafana-dashboard.json` | Dashboard Grafana. Import vào Grafana rồi chọn data source Prometheus |
| `alerts.yaml` | Luật cảnh báo Prometheus. Helm chart dùng bản sao `deploy/helm/rustpilot/files/alerts.yaml`; CI kiểm tra hai file giống nhau |
| `alerts.test.yaml` | Test của luật: `promtool test rules alerts.test.yaml` |

Thu thập metrics:

- Server: `GET /api/v1/metrics`, cần một API token có quyền viewer (mục 5 của `docs/runbooks/cluster.md`).
- Worker: `GET :9090/metrics`, không cần token.
- Trên Kubernetes có Prometheus Operator: `helm … --set monitoring.enabled=true` tạo sẵn ServiceMonitor, PodMonitor và PrometheusRule.

## Metrics

Server:

| Metric | Loại | Ý nghĩa |
|---|---|---|
| `rustpilot_tasks{state}` | gauge | Số task trong database theo trạng thái |
| `rustpilot_tasks_finished_total{state}` | counter | Task kết thúc từ lúc server khởi động, theo trạng thái cuối |
| `rustpilot_task_steps_total` | counter | Tổng số bước của các task đó |
| `rustpilot_task_duration_seconds` | histogram | Từ lúc tạo task tới lúc kết thúc, gồm cả thời gian chờ |
| `rustpilot_llm_tokens_total{kind}` | counter | Token theo loại: `input` (phần không cache), `cache_read`, `cache_write`, `output` |
| `rustpilot_llm_cost_usd_total` | counter | Chi phí gọi model, USD |
| `rustpilot_event_delay_seconds` | histogram | Từ lúc event được tạo (trên worker) tới lúc server nhận |
| `rustpilot_events_written_total` | counter | Event đã ghi vào database |
| `rustpilot_ws_clients` | gauge | Kết nối WebSocket đang mở |
| `rustpilot_queue_pending`, `rustpilot_queue_taken` | gauge | Job chờ; job worker đã nhận nhưng chưa xong (chỉ ở chế độ cụm) |
| `rustpilot_workers`, `rustpilot_workers_draining` | gauge | Worker còn gửi heartbeat; worker đang dừng |
| `rustpilot_worker_slots`, `rustpilot_worker_slots_busy` | gauge | Tổng slot; slot đang chạy task |

Worker:

| Metric | Loại | Ý nghĩa |
|---|---|---|
| `rp_worker_slots`, `rp_worker_running`, `rp_worker_draining` | gauge | Slot, task đang chạy, đang dừng |
| `rp_worker_memory_rss_bytes{process}` | gauge | RAM thường trú: `worker` (chính nó), `browsers` (mọi process con). Trang nhớ dùng chung được tính trong từng process, nên đây là cận trên |
| `rp_worker_child_processes` | gauge | Số process con (Chrome và các process của nó) |

Counter tính từ lúc process khởi động. `rate()` và `increase()` của Prometheus tự xử lý việc khởi động lại.

## Cảnh báo

| Cảnh báo | Mức | Khi nào |
|---|---|---|
| `RustPilotTaskFailureRate` | warning | Trên 20% task thất bại trong 30 phút, khi có ít nhất 10 task |
| `RustPilotCostSpike` | warning | Chi phí 1 giờ qua lớn hơn 3 lần trung bình mỗi giờ của ngày trước, và trên 1 USD |
| `RustPilotQueueStuck` | critical | Có task chờ nhưng 15 phút không task nào kết thúc |
| `RustPilotNoWorkers` | critical | Có task chờ nhưng không có worker |
| `RustPilotWorkersSaturated` | info | Trên 90% slot bận suốt 15 phút |
| `RustPilotEventsLate` | warning | Event tới server chậm hơn 300 ms (p95) |
| `RustPilotBrowserProcessesLeft` | warning | Worker rảnh 30 phút mà vẫn giữ trên 15 process con |
| `RustPilotServerMetricsMissing` | critical | Không thu thập được metrics của server |

Cách xử lý từng cảnh báo: `docs/runbooks/incidents.md`.

## Trace

Đặt `OTEL_EXPORTER_OTLP_ENDPOINT` (OTLP/HTTP, ví dụ `http://jaeger:4318`) cho server và worker. Một task là một trace, gồm các span:

- `task.queue` trên server;
- `task.run` trên worker. Worker nhận ngữ cảnh trace qua job trong NATS (W3C `traceparent`);
- trong đó có `llm.turn` (model, số token) và `browser.actions` (tên các lệnh).

Task chuyển sang worker khác vẫn nằm trong trace đó.
