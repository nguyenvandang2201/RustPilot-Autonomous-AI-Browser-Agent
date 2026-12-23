# Báo cáo Phase 6: Phân tán và production, v1.0

- **Ngày:** 2026-12-23
- **Nhánh:** `phase-6`
- **Phạm vi:** IMPLEMENTATION_PLAN.md mục 9, Phase 6

Phase này đưa RustPilot lên v1.0 và thêm:

- **Chế độ cụm.**
  - `rustpilot serve --nats …` làm API, UI và coordinator.
  - Binary mới `rp-worker` chạy agent và Chromium.
  - Hai bên nói chuyện qua NATS JetStream:
    - hàng đợi job;
    - stream event;
    - KV cho điều khiển, lease và heartbeat;
    - object store cho checkpoint;
    - request/reply cho phê duyệt;
    - live view.
- **Chịu lỗi.**
  - Checkpoint mã hoá sau mỗi bước, gồm hội thoại, tab, cookie và localStorage.
  - Worker chết thì task chạy tiếp ở worker khác.
  - Drain khi nhận SIGTERM.
  - Coordinator khởi động lại thì theo dõi tiếp mọi task.
- **Postgres và S3** cho `rp-store`; SQLite vẫn là mặc định.
- **Quan sát.**
  - Trace OpenTelemetry từ server tới lượt gọi model.
  - Metrics mới, dashboard Grafana, luật cảnh báo có test.
- **Triển khai.**
  - Image server và worker.
  - Compose cho cụm.
  - Helm chart với KEDA, NetworkPolicy, PDB, Prometheus Operator.
  - Workflow phát hành: Trivy, cosign, SBOM.
- **Chi phí.** Prompt cache 1 giờ và fast mode, chọn theo vai trò.
- **Phát hành.**
  - Semver 1.0.0 và `CHANGELOG.md`.
  - Runbook trong `docs/runbooks/`.
  - `rustpilot db backup` và `rustpilot db downgrade`.

Mọi tiêu chí đo được tại máy đều có test tự động, chạy với NATS, Postgres và S3 thật (binary chạy trong WSL), model giả lập và trình duyệt giả hoặc Chrome thật.

Bốn việc cần máy thật, thời gian dài hoặc credential, chưa làm:

- soak 24 giờ;
- chaos 2 giờ;
- benchmark `real-50` (cần API key và website thật);
- chạy trên Kubernetes thật.

## 1. Tiêu chí nghiệm thu

| Tiêu chí | Kết quả | Bằng chứng |
|---|---|---|
| Cụm 1 server + 4 worker chạy 200 task đồng thời (mock LLM 2–5 s); 100% task kết thúc ở trạng thái cuối hợp lệ | **Đạt** | `crates/rp-server/tests/cluster_load.rs`. Server thật và 4 worker × 50 slot trên NATS thật. Model giả lập mất 2–5 giây mỗi lượt; trình duyệt giả. Kết quả: 200/200 task `succeeded`. Mỗi task có đúng 1 `task_started` và 1 `task_finished`; event đánh số liên tục, không thiếu, không trùng. Số liệu ở mục 2. |
| Chaos: kill ngẫu nhiên 1 worker mỗi 10 phút trong 2 giờ → không mất task; task bị ảnh hưởng tiếp tục trong ≤ 60 s | **Đạt ở mức 1 lần kill + 1 lần drain trong 60 giây; bản 2 giờ chưa chạy** | Cùng test trên: giây thứ 4 giết một worker (abort, không kịp dọn dẹp gì); giây thứ 6 drain một worker khác; giây thứ 6 bật worker thứ năm. Kết quả: không task nào mất. 88 hội thoại được tiếp tục từ checkpoint. 50 task phải chuyển worker, lâu nhất im lặng 40 giây. `a_drained_worker_hands_its_task_to_another` và `a_job_given_back_comes_again_and_a_copy_is_dropped` kiểm tra riêng từng đường. |
| Soak 24 giờ trên một node: RSS tăng < 5%; không rò process Chrome; lỗi hệ thống < 0,5% | **Chưa chạy** | Đã có công cụ đo: metrics `rp_worker_memory_rss_bytes`, `rp_worker_child_processes` và cảnh báo `RustPilotBrowserProcessesLeft`. Phase 5 đã chạy soak 60 giây với 20 phiên trên Chrome thật mà không rò context. |
| Trace của một task xem được đầu–cuối trong Jaeger/Tempo | **Đạt** | Chạy binary thật với Jaeger 2 (OTLP/HTTP): `rustpilot serve --nats`, `rp-worker`, Chrome thật. Một trace id duy nhất đi từ `task.queue` (dịch vụ server) qua `task.run` (dịch vụ worker) tới `llm.turn`. Worker nhận ngữ cảnh trace qua trường `traceparent` của job. Task chuyển worker vẫn nằm trong trace đó. |
| Nâng cấp kiểu rolling không làm gián đoạn task đang chạy (drain worker) | **Đạt trong test; chưa chạy trên Kubernetes** | Test drain ở trên. Chart: worker `RollingUpdate`, `maxUnavailable: 0`, `terminationGracePeriodSeconds` = drain + 30, `/readyz` trả 503 khi drain; server `Recreate`. Task tiếp tục khi coordinator khởi động lại: `tasks_go_on_after_the_server_restarts`. Yêu cầu duyệt gửi lúc không có coordinator chờ đến khi có: `an_approval_asked_while_no_coordinator_is_up_waits_for_one`. |
| `real-50` ≥ 75% và có báo cáo chi phí trên mỗi task hoàn thành | **Chưa chạy** (cần API key và website thật) | `rustpilot eval --suite tests/suites/real-50.yaml --runs 3` đã có từ Phase 3 và báo chi phí trên mỗi task hoàn thành. Phase này thêm giá của cache 1 giờ và fast mode vào phép tính. |

Kiểm tra trên máy phát triển (WSL Ubuntu 24.04):

- `cargo fmt` sạch.
- Clippy sạch cho:
  - toàn workspace;
  - `rp-web` trên `wasm32`;
  - toàn workspace trên target `x86_64-pc-windows-gnu`, vì CI chạy test trên Windows mà máy này không có Rust cho Windows.
- 341 test thường đều qua (thêm 41 so với Phase 5).
- 98 test của `rp-store`, `rp-orchestrator` và `rp-server` đều qua khi có NATS, Postgres 16 và S3 (versitygw): giống job `cluster` mới của CI.
- 57 test cần Chrome đều qua (thêm 1).
- Load test đều qua trong cả 3 lần chạy (57–60 giây mỗi lần; số liệu các lần gần như trùng nhau).
- `promtool check rules` và `promtool test rules` qua.
- `helm lint --strict` qua.
- `helm template` qua cả khi bật mọi tuỳ chọn.
- `cargo deny` sạch.
- `cargo audit --deny warnings` sạch, sau khi thêm RUSTSEC-2026-0620 vào danh sách bỏ qua (mục 5).

## 2. Hiệu năng

| Chỉ số | Ngưỡng | Đo được | Cách đo |
|---|---|---|---|
| Phiên đồng thời trên một node 16 vCPU/32 GB | ≥ 20 (mục tiêu 30) | Chưa đo trên máy 16 vCPU | Phase 5: 20 phiên Chrome song song trên máy phát triển, không rò, không deadlock |
| Throughput coordinator (submit + dispatch) | ≥ 200 task/phút | 200 task nộp trong 0,8 s; 200 task được worker nhận ngay khi có slot | Load test |
| Độ trễ event worker → UI qua NATS | p95 < 300 ms | p50 ≤ 5 ms, p95 ≤ 10 ms (3.373 event) | Histogram `rustpilot_event_delay_seconds` của server, đo trong load test và assert p95 ≤ 300 ms |
| Thời gian khôi phục task sau khi worker chết | p95 < 60 s | Lâu nhất 40 s, p50 37 s (50 task chuyển worker) | Load test: khoảng lặng dài nhất giữa hai event của task bị chuyển |

Kết quả một lần chạy load test:

```
200 tasks on 4 workers: submitted in 0.8s, all ended after 57.3s; task time p50 11.4s p95 47.7s;
88 conversations resumed, 50 tasks went quiet while moving, longest pause p50 37.0s max 40.0s;
3373 events reached the server, delay p50 <= 0.005s p95 <= 0.01s
```

Khoảng 40 giây khôi phục gồm hai phần:

- Worker bị giết: lease (30 s) và ACK_WAIT của JetStream (30 s) cùng hết hạn, rồi worker khác nhận job.
- Worker bị drain: trả job ngay khi hết thời gian grace.

Muốn khôi phục nhanh hơn thì giảm hai thời hạn này. Đổi lại, worker phải gửi heartbeat dày hơn và tải lên NATS tăng.

## 3. Kiểm thử

| Plan yêu cầu | Đã làm |
|---|---|
| Test tích hợp với NATS, Postgres, MinIO | Có. Test bật khi có biến `RP_TEST_NATS_URL`, `RP_TEST_PG_URL`, `RP_TEST_S3_*`; job CI `cluster` tải bản phát hành của `nats-server` và `versitygw`, Postgres chạy bằng `services:`. Không dùng `testcontainers` (mục 5). |
| Chaos test: kill process | Có: worker bị abort giữa chừng (load test, `a_job_given_back_comes_again…`) |
| Chaos test: cắt mạng worker ↔ NATS | **Chưa có test riêng.** Khi mất NATS lâu hơn 30 giây, lease hết hạn, worker dừng task (`LostLease`) và task được chạy tiếp từ checkpoint. Đường này giống hệt đường worker chết, đã được kiểm tra ở trên. |
| Load test bằng mock LLM | Có: `cluster_load.rs`, chạy trong CI |
| Test migration DB lên xuống | Có: `migrations_go_down_and_up_again` (SQLite trong bộ nhớ, trên file, và Postgres khi có `RP_TEST_PG_URL`) |
| Test khôi phục từ backup | Có: `a_backup_restores_tasks_events_and_files`; lệnh `rustpilot db backup` chạy thử trên binary thật |

Test mới đáng chú ý ngoài các test đã nêu:

- `a_task_whose_cluster_state_was_lost_ends_instead_of_starting_over`: NATS mất dữ liệu thì task đang chạy kết thúc với lỗi `Interrupted`, không chạy lại từ đầu.
- `the_hour_long_cache_and_fast_mode_are_asked_for_and_priced`: request gửi `cache_control.ttl = "1h"` và `speed = "fast"`; chi phí tính đúng giá.
- `events_are_split_below_the_message_limit`: event lớn được chia nhỏ cho vừa `max_payload` của NATS.
- `a_checkpoint_is_sealed_and_saved_in_parts`: checkpoint mã hoá, chia phần, đọc lại đúng.
- `children_are_found_and_counted`: đếm process con và RAM của worker trên Linux.
- Test luật cảnh báo (`deploy/observability/alerts.test.yaml`).

## 4. Bảo mật

| Plan yêu cầu | Đã làm |
|---|---|
| mTLS hoặc NATS credentials (NKey/JWT) giữa các node | `--nats-creds`, `--nats-nkey-file`, `--nats-ca`, `--nats-cert`/`--nats-key`. **Chưa chạy thử với NATS có bật TLS hay xác thực.** |
| Secret qua Kubernetes Secret, không vào image | Chart chỉ nhận tên một Secret có sẵn (dùng được với External Secrets). Values không có trường nào chứa secret. Image không chứa secret. |
| Network policy: worker chỉ ra Internet qua egress proxy, không vào mạng nội bộ ngoài NATS/S3 | Worker không nhận kết nối nào. Ra ngoài chỉ được DNS, NATS và cổng 80/443, trừ các dải nội bộ và `169.254.0.0/16`. Có `worker.egressProxy` thì chỉ ra qua proxy. **Chưa kiểm tra trên một cụm có CNI thực thi NetworkPolicy.** |
| Image ký (cosign) và quét lỗ hổng (Trivy) | `release.yml`: Trivy chặn phát hành khi có lỗ hổng HIGH hay CRITICAL đã có bản vá; cosign ký keyless; SBOM và provenance. Mọi action bên thứ ba được ghim theo commit SHA (Trivy action từng bị chiếm tag). **Chưa chạy:** chỉ chạy khi đẩy tag. |
| Quyền tối thiểu cho service account | Mỗi vai trò có ServiceAccount riêng, không mount token. Pod chạy user 10001, không có capability, root filesystem chỉ đọc, `allowPrivilegeEscalation: false`. |

Thêm:

- **Checkpoint mã hoá** ChaCha20-Poly1305 bằng `RP_CHECKPOINT_KEY`. Không có khoá thì log cảnh báo.
- **Secret của redactor không vào checkpoint**, để giá trị secret không nằm trong NATS. Hệ quả: sau khi chuyển worker, giá trị do agent gõ từ kho secret vẫn được che, vì kho secret nằm trên worker. Nhưng mật khẩu người dùng gõ trực tiếp ở bước trước không còn trong danh sách che của worker mới.
- **Phê duyệt không vào checkpoint.** Thay cho idempotency key trong plan (mục 5).
- **`/metrics` của server cần token.** Chart đọc token từ Secret.

## 5. Khác thiết kế trong plan

1. **Hai binary thay vì một binary chọn vai trò bằng feature flag.**
   - Server là `rustpilot serve --nats`; worker là `rp-worker`. Cả hai cùng codebase và dùng chung các crate.
   - Lý do: image server không cần Chrome, image worker không cần web UI.
   - `rp-worker` dùng lại các tham số dòng lệnh về NATS bằng `#[path = "../../rustpilot/src/cluster_args.rs"]`, thay vì tạo một crate chỉ cho vài struct.
2. **Bố cục source.**
   - `rp-orchestrator` không có `queue/nats.rs`, `bus/nats.rs`, `checkpoint.rs`, `lease.rs`. Tất cả nằm trong module `dist/`: `mod.rs` cho kết nối, stream, KV, lease; `wire.rs`; `checkpoint.rs`; `worker.rs`.
   - Hàng đợi NATS có API async riêng, không cài trait `TaskQueue`. Trait đó đồng bộ và giả định cùng một process, nên không diễn đạt được ack, lease và giao lại.
   - `rp-store` không có `pg/`. Một `Store` duy nhất trên `sqlx::AnyPool`, với migration trong `migrations/sqlite` và `migrations/postgres`.
   - `deploy/k8s` thay bằng Helm chart `deploy/helm`.
3. **Subject event:** `rp[.ns].ev.<task>` thay cho `tasks.<id>.events`, để mọi subject của một deployment nằm dưới một tiền tố, và `--namespace` tách được nhiều deployment.
4. **Không dùng `testcontainers`.** Máy phát triển (WSL) không có Docker. Test dùng binary thật của NATS, Postgres và versitygw, bật bằng biến môi trường. CI làm giống vậy.
5. **versitygw thay MinIO** khi test S3, vì versitygw có bản build sẵn để tải. Client S3 tự viết chữ ký SigV4 thay vì kéo `aws-sdk-s3` và các phụ thuộc của nó; đã chạy với versitygw. Chưa chạy với AWS S3 thật.
6. **Worker dùng Chromium của Debian thay vì `chrome-headless-shell`.** `chrome-headless-shell` không có gói Debian. Chromium cho phép giữ sandbox với user thường và có font tiếng Việt, CJK. Đổi lại image lớn hơn.
7. **Idempotency key → không lưu phê duyệt.** Plan muốn hành động đã duyệt không bị lặp khi khôi phục mà chưa hỏi lại. Cách làm ở đây đạt cùng bảo đảm:
   - checkpoint không bao giờ chứa phê duyệt;
   - hành động đang dở khi worker chết được báo cho model là "có thể đã hoặc chưa có hiệu lực";
   - model đề xuất lại thì policy hỏi lại.

   Test: `a_run_stopped_during_an_action_goes_on_elsewhere`.
8. **Giới hạn ở chế độ cụm.**
   - Không chạy được task research (API trả 400). Research cần mọi researcher trong cùng một process, để chia ngân sách và trích dẫn.
   - Không có takeover.
   - Một coordinator.
   - Worker không dùng site hints.
9. **Đòn bẩy chi phí.**
   - Đã thêm: `cache_ttl = "1h"`, `speed = "fast"` theo vai trò. Model phụ (planner) chép thiết lập của model chính.
   - Chưa làm: message threads (beta).
   - Chưa đo đòn bẩy nào, vì cần API key; `rustpilot eval` đo được khi có key.
10. **Trace của worker chỉ nằm trên worker và bị xoá khi task kết thúc.** Event và ảnh chụp đã về server rồi.
11. **Load test dùng trình duyệt giả.** 200 Chrome thật không vừa máy phát triển. Đường của Chrome thật qua cụm đã chạy riêng: binary thật, một task, Chrome for Testing.
12. **Advisory bỏ qua: RUSTSEC-2026-0620** (`curve25519-dalek` 4.1.3).
    - Đi qua `async-nats` 0.53 (bản mới nhất) → `nkeys` 0.4 → `ed25519-dalek` 2. Bản vá 5.1 là major mới, chưa crate nào trong chuỗi dùng.
    - Không bị ảnh hưởng: lỗi chỉ ở backend AVX-512, mà bản 4.1.3 chỉ chọn backend này khi build bằng nightly; ta build bằng stable. `nkeys` cũng chỉ ký nonce bằng khoá của mình.
    - Ghi lý do trong `.cargo/audit.toml` và `deny.toml`. Bỏ dòng này khi `async-nats` lên `nkeys` 0.6.

## 6. Lỗi tìm ra và đã sửa trong phase

- **Task bị bắt đầu hai lần.** Worker chết trước checkpoint đầu tiên thì worker sau bắt đầu lại từ đầu. Sửa: lưu checkpoint ngay sau lượt gọi model đầu (bước 0).
- **Có thể thiếu event sau khi khôi phục.** Checkpoint được lưu trước khi event của nó gửi xong. Sửa: lưu checkpoint chỉ sau khi mọi event trước nó đã tới NATS.
- **Task chạy ngầm sau khi job bị huỷ.** Tiến trình nền (gia hạn lease, gửi event) có thể sống tiếp sau khi job bị huỷ. Sửa: chúng bị dừng khi job kết thúc.
- **Ảnh lớn chặn event.** Ảnh chụp lớn hơn `max_payload` khiến mọi event của task bị chặn tới 5 phút. Sửa: bỏ ảnh đó và ghi cảnh báo.
- **Mất dữ liệu NATS, task chạy lại từ đầu.** Khi đó số thứ tự event mới đè lên event cũ. Sửa: task kết thúc với lỗi `Interrupted`.
- **Phê duyệt bị từ chối khi server khởi động lại.** Trong lúc coordinator khởi động lại, yêu cầu duyệt bị coi là bị từ chối. Sửa: worker gửi lại cho đến khi có coordinator.
- **Server không xuất trace.** Bộ lọc log mặc định `warn` tắt cả span. Sửa: trace có bộ lọc riêng (`RP_TRACE_FILTER`, mặc định `info`).
- **Log lẫn mã màu.** Log của container chứa mã màu ANSI. Sửa: chỉ tô màu khi stderr là terminal.
- **`cluster_load` panic trong job `browser` của CI.** Test panic khi thiếu NATS. Sửa: tự bỏ qua.

## 7. Việc chủ repo cần làm trên máy thật

1. **CI.** Xem lần chạy đầu của các job mới:
   - `cluster`: tải `nats-server` và `versitygw` từ GitHub;
   - `helm`: tải `promtool`;
   - `docker`: build ba image, lần đầu khoảng 15–20 phút mỗi image.
2. **Docker.** Trên một máy có Docker:
   - `docker compose -f deploy/docker/compose.cluster.yaml up --build --scale worker=2`;
   - chạy một task, kiểm tra log worker không có `No usable sandbox`;
   - thử `docker compose stop worker` khi task đang chạy: task phải chuyển sang worker còn lại.
3. **Kubernetes.** Cài chart trên một cụm có KEDA, Prometheus Operator và CNI thực thi NetworkPolicy (Calico, Cilium):
   - kiểm tra worker không gọi được `http://<ip-pod-khác>` và `169.254.169.254`;
   - kiểm tra KEDA scale theo hàng đợi;
   - `helm upgrade` khi đang có task chạy.
4. **NATS có bảo mật.** Chạy với `--nats-creds` (hoặc NKey) và TLS.
5. **Model thật.**
   - `ant auth login` hoặc đặt `ANTHROPIC_API_KEY`;
   - `rustpilot eval --suite tests/suites/real-50.yaml --runs 3`;
   - so `cache_ttl = "1h"` với mặc định trên cùng bộ task, mỗi bên 3 lần.
6. **Soak và chaos.**
   - Soak 24 giờ: một node, task lặp liên tục; theo dõi `rp_worker_memory_rss_bytes` và `rp_worker_child_processes`.
   - Chaos 2 giờ: `kubectl delete pod` một worker ngẫu nhiên mỗi 10 phút; theo dõi `rustpilot_tasks_finished_total{state="failed"}`.
7. **Phát hành.**
   - Merge, rồi đẩy tag `v1.0.0`. Workflow `Release` kiểm tra tag khớp version trong `Cargo.toml` và `Chart.yaml`.
   - Xem kết quả Trivy. Lỗ hổng chấp nhận được thì ghi vào `.trivyignore`, kèm lý do.
   - Đặt package trên ghcr.io thành public nếu muốn.
   - Thử `cosign verify` như trong `docs/runbooks/cluster.md`.
