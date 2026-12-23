# Chạy RustPilot dạng cụm

Runbook này dành cho người cài đặt và vận hành RustPilot trên nhiều máy hoặc trên Kubernetes. Muốn chạy trên một máy thì không cần đọc: `rustpilot serve` vẫn chạy được một mình như trước (xem README).

## 1. Các thành phần

```
trình duyệt người dùng ──HTTPS──▶ rustpilot serve --nats …   (1 bản: API, UI, coordinator)
                                      │            │
                                   Postgres      S3 (ảnh chụp, báo cáo)
                                      │
                              NATS JetStream ◀────▶ rp-worker × N (agent + Chromium)
                                                         │
                                                    Internet (qua egress proxy nếu có)
```

| Thành phần | Số bản | Giữ gì |
|---|---|---|
| `rustpilot serve --nats …` | **1** (v1.0 chưa hỗ trợ nhiều coordinator) | Không giữ trạng thái riêng; mọi thứ nằm trong Postgres, S3 và NATS |
| `rp-worker` | 1…N, tự co giãn theo hàng đợi | Không giữ gì lâu dài: trace của task đang chạy nằm trong `RP_RUNS_DIR` và bị xoá khi task kết thúc |
| NATS JetStream | 1 (thử nghiệm) hoặc 3 (thật) | Hàng đợi job, event chưa được coordinator nhận, trạng thái điều khiển (pause/cancel), lease, danh sách worker, checkpoint |
| Postgres 14+ | 1 (dùng dịch vụ có sẵn backup) | Task, event, bước, tài khoản, token, audit log |
| S3 hoặc tương thích S3 | 1 bucket | Ảnh chụp từng bước, báo cáo |

Không có S3 thì server lưu file vào `--data-dir`. Khi đó volume dữ liệu không được mất.

Những gì đi qua NATS:

- **Stream `RP[_NS]_JOBS`** (work queue): mỗi task là một job. Worker lấy job qua consumer bền `workers`.
- **Stream `RP[_NS]_EVENTS`**: event, ảnh chụp và thông báo kết thúc do worker gửi về. Coordinator đọc qua consumer bền `coordinator`. Stream giữ 7 ngày.
- **KV `rp[_ns]_control`**: trạng thái người dùng muốn (chạy, tạm dừng, huỷ).
- **KV `rp[_ns]_leases`**: worker nào đang giữ task nào. Hết hạn sau 30 s nếu không gia hạn.
- **KV `rp[_ns]_workers`**: heartbeat của worker, 30 s.
- **Object store `rp[_ns]_checkpoints`**: checkpoint sau mỗi bước, mã hoá bằng `RP_CHECKPOINT_KEY`.
- **Request/reply `approve.<task>`**: xin phê duyệt hành động. **`frames.<task>`**: hình live view.

`_NS` là `--namespace` (`RP_NAMESPACE`). Đặt namespace khi nhiều môi trường (staging, prod) dùng chung một NATS.

## 2. Chuẩn bị

### NATS

- Bật JetStream (`-js`) và cho nó một thư mục bền (`-sd`).
- Thật thì chạy 3 node và đặt `--nats-replicas 3` (`RP_NATS_REPLICAS=3`) cho cả server lẫn worker.
- Đặt `max_payload` 8 MB (mặc định 1 MB). Event được chia nhỏ cho vừa mọi giới hạn. Còn ảnh chụp lớn hơn giới hạn thì bị bỏ, kèm cảnh báo trong log worker (`is over the NATS message limit`).
- Xác thực, chọn một trong hai:
  - file credentials (JWT + NKey): `--nats-creds` / `RP_NATS_CREDS`;
  - NKey seed: `--nats-nkey-file`.
- TLS: `--nats-ca`. Mutual TLS thì thêm `--nats-cert` và `--nats-key`.

Quyền tối thiểu cho user NATS của worker: publish và subscribe trên `rp[.ns].>`, `$JS.API.>`, `$KV.rp[_ns]_*.>`, `$O.rp[_ns]_checkpoints.>` và `_INBOX.>`. Server cần cùng các quyền đó.

### Postgres

Tạo database và user riêng. Server tự chạy migration khi khởi động. URL đưa qua `RP_DATABASE_URL` (mật khẩu nằm trong URL hoặc trong `PGPASSWORD`), không đưa lên dòng lệnh.

### S3

Tạo bucket (server tạo nếu chưa có và có quyền tạo). Quyền cần có: `s3:GetObject`, `s3:PutObject`, `s3:DeleteObject`, `s3:ListBucket` trên bucket đó.

| Biến | Ý nghĩa |
|---|---|
| `RP_S3_BUCKET` | Tên bucket |
| `RP_S3_ENDPOINT` | Bỏ trống với AWS; MinIO, versitygw, Ceph thì là URL của server |
| `RP_S3_REGION` | Mặc định `us-east-1` |
| `RP_S3_PREFIX` | Tiền tố cho mọi object, ví dụ `rustpilot/` |
| `RP_S3_ACCESS_KEY`, `RP_S3_SECRET_KEY` | Khoá truy cập |

### Khoá checkpoint

Checkpoint chứa hội thoại với model, cookie và localStorage của các tab. Mọi worker phải dùng **cùng một** khoá:

```sh
head -c 32 /dev/urandom | base64      # đưa vào RP_CHECKPOINT_KEY của mọi worker
```

- Không có khoá thì worker vẫn chạy nhưng checkpoint nằm trong NATS ở dạng rõ, và log có cảnh báo.
- Khi đổi khoá, checkpoint cũ không đọc được nữa. Task đang dở sẽ kết thúc với lỗi "its checkpoint cannot be read". Muốn đổi khoá thì làm như nâng cấp (xem [upgrade.md](upgrade.md)): drain hết worker trước, rồi mới đổi.

### Credential của model

Worker gọi model; server ở chế độ cụm thì không. Đưa `ANTHROPIC_API_KEY` vào worker qua Secret, hoặc mount profile của `ant auth login` vào `~/.config/anthropic/` của user `rustpilot`.

## 3. Chạy

### Docker Compose (một máy, để thử)

```sh
export RP_CHECKPOINT_KEY=$(head -c32 /dev/urandom | base64)
export ANTHROPIC_API_KEY=…            # hoặc mount profile của ant auth login
docker compose -f deploy/docker/compose.cluster.yaml up -d --build --scale worker=2
docker compose -f deploy/docker/compose.cluster.yaml run --rm server user add admin --role admin --data-dir /data
# http://127.0.0.1:7878
```

### Kubernetes (Helm)

```sh
kubectl create secret generic rustpilot \
  --from-literal=ANTHROPIC_API_KEY=… \
  --from-literal=RP_CHECKPOINT_KEY="$(head -c32 /dev/urandom | base64)" \
  --from-literal=RP_DATABASE_URL='postgres://rustpilot:…@postgres/rustpilot' \
  --from-literal=RP_S3_ACCESS_KEY=… --from-literal=RP_S3_SECRET_KEY=…
helm install rustpilot oci://ghcr.io/<owner>/charts/rustpilot --version 1.0.0 \
  --set nats.url=nats://nats:4222 --set server.s3.bucket=rustpilot
```

Secret có thể do External Secrets tạo. Chart chỉ cần tên của nó (`secrets.existingSecret`) và không bao giờ nhận secret qua values.

Những gì chart dựng sẵn:

- **Server:**
  - Deployment, 1 replica, kiểu `Recreate`;
  - PVC cho `--data-dir`;
  - Service cổng 7878.
- **Worker:**
  - Deployment `RollingUpdate` với `maxUnavailable: 0`; `terminationGracePeriodSeconds` = `RP_DRAIN_GRACE` + 30;
  - `/dev/shm` là emptyDir trong RAM;
  - root filesystem chỉ đọc;
  - user 10001, bỏ mọi capability;
  - PodDisruptionBudget.
- **KEDA ScaledObject** theo số job chờ trong consumer `workers`. Đặt `autoscaling.enabled=false` nếu không có KEDA. KEDA đọc độ sâu hàng đợi từ cổng giám sát của NATS (`nats.monitoringEndpoint`, cổng 8222).
- **NetworkPolicy:**
  - worker không nhận kết nối nào (trừ probe của kubelet, và Prometheus khi bật monitoring);
  - worker chỉ ra được DNS, NATS và web (cổng 80/443), không vào được dải mạng nội bộ và `169.254.0.0/16`;
  - có `worker.egressProxy` thì worker chỉ ra Internet qua proxy đó; thêm luật vào `networkPolicy.extraEgress` để pod tới được proxy;
  - server nhận cổng 7878, ra DNS, NATS, Postgres và 443.
- **ServiceAccount** riêng cho từng vai trò, không mount token Kubernetes.

Ảnh image được ký bằng cosign khi phát hành. Kiểm tra trước khi cài:

```sh
cosign verify ghcr.io/<owner>/rustpilot-worker:1.0.0 \
  --certificate-identity-regexp 'https://github.com/<owner>/<repo>/.github/workflows/release.yml@refs/tags/v.*' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

### Sandbox của Chrome

Worker chạy Chrome **có** sandbox. Cần hai điều:

- profile seccomp `deploy/docker/chrome-seccomp.json`: Docker có sẵn trong compose; Kubernetes đặt qua `worker.seccompProfile` (localhost profile trên node) hoặc `RuntimeDefault` nếu runtime cho phép `clone` với `CLONE_NEWUSER`;
- node cho phép user namespace không đặc quyền (xem `deploy/docker/README.md`).

Log có `No usable sandbox` nghĩa là thiếu một trong hai. Đừng sửa bằng `RP_CHROME_NO_SANDBOX=1` trong môi trường thật.

## 4. Biến môi trường

### Chung (server và worker)

| Biến | Cờ | Ý nghĩa |
|---|---|---|
| `RP_NATS_URL` | `--nats` | Các server NATS, cách nhau bởi dấu phẩy |
| `RP_NATS_CREDS` / `RP_NATS_NKEY_FILE` | `--nats-creds` / `--nats-nkey-file` | Xác thực NATS |
| `RP_NATS_CA`, `RP_NATS_CERT`, `RP_NATS_KEY` | `--nats-ca` … | TLS, mutual TLS |
| `RP_NAMESPACE` | `--namespace` | Tách môi trường trên cùng NATS (`a-z`, `0-9`, `_`, tối đa 32 ký tự) |
| `RP_NATS_REPLICAS` | `--nats-replicas` | 1 hoặc 3 |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | | Bật trace OTLP/HTTP, ví dụ `http://jaeger-collector:4318` |
| `OTEL_SERVICE_NAME` | | Mặc định `rustpilot` / `rp-worker` |
| `RP_TRACE_FILTER` | | Span nào được xuất, mặc định `info` |
| `RUST_LOG` | | Log ra stderr |

### Chỉ server

| Biến | Ý nghĩa |
|---|---|
| `RP_DATABASE_URL` | `postgres://…`; bỏ trống thì dùng SQLite trong `--data-dir` |
| `RP_S3_*` | Xem mục 2 |

Cờ quen thuộc của `serve` vẫn dùng được: `--allow-remote`, `--trust-proxy`, `--tls-cert`/`--tls-key`, `--policy`.

### Chỉ worker

| Biến | Mặc định | Ý nghĩa |
|---|---|---|
| `RP_WORKER_ID` | host name | Tên duy nhất trong cụm |
| `RP_WORKER_SLOTS` | 2 | Số task chạy cùng lúc (1–32), mỗi task một browser context |
| `RP_CHECKPOINT_KEY` | | 32 byte base64, giống nhau trên mọi worker |
| `RP_DRAIN_GRACE` | 120 | Giây cho task đang chạy kết thúc khi worker nhận SIGTERM |
| `RP_APPROVAL_TIMEOUT` | 300 | Giây chờ người duyệt hành động |
| `RP_RUNS_DIR` | | Trace của task đang chạy (image đặt `/tmp/runs`) |
| `RP_HEALTH_BIND` | | `/healthz`, `/readyz`, `/metrics` (image đặt `0.0.0.0:9090`) |
| `RP_POLICY` | `default` | Profile policy, cho egress proxy của Chrome |
| `RP_LLM_CONFIG` | `config/llm.toml` có sẵn | Cấu hình model |
| `RP_VAULT`, `RP_VAULT_PASSPHRASE` | | Kho secret agent được gõ |
| `ANTHROPIC_API_KEY` | | Credential Claude |

## 5. Giám sát

- Server: `GET /api/v1/metrics`, cần API token. Tạo một token chỉ xem rồi đưa vào Secret dưới khoá `RP_METRICS_TOKEN`:

  ```sh
  rustpilot user add prometheus --role viewer --data-dir … --database-url …
  rustpilot token create prometheus --name prometheus --data-dir … --database-url …
  ```

- Worker: `:9090/metrics`, không cần token, chỉ mở cho namespace của Prometheus.
- `--set monitoring.enabled=true` tạo ServiceMonitor, PodMonitor và PrometheusRule (cần Prometheus Operator).
- Dashboard Grafana và luật cảnh báo nằm trong [`deploy/observability/`](../../deploy/observability/README.md).
- Trace: đặt `otlpEndpoint` của chart (hoặc `OTEL_EXPORTER_OTLP_ENDPOINT`). Một task hiện thành một trace: `task.queue` (server) → `task.run` (worker) → `llm.turn` / `browser.actions`.

## 6. Giới hạn của v1.0

- Một coordinator. Khi nó khởi động lại, worker vẫn chạy tiếp. Event chờ trong NATS và được nhận khi coordinator lên lại.
- Không có task research ở chế độ cụm (API trả 400); chạy research trên một server riêng không có `--nats`.
- Không có "takeover" (người dùng điều khiển trình duyệt của agent) ở chế độ cụm.
- Worker không dùng gợi ý theo trang web (site hints) học từ lần chạy trước.
- Task dừng quá 7 ngày (chờ duyệt, tạm dừng) mất event trong NATS. Coordinator khởi động lại sẽ kết thúc nó với lỗi `Interrupted` thay vì chạy lại từ đầu.

Khi có sự cố, xem [incidents.md](incidents.md).
