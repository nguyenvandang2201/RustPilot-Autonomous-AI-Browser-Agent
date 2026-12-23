# Xử lý sự cố

Mỗi mục ứng với một cảnh báo trong `deploy/observability/alerts.yaml`, hoặc một triệu chứng người dùng báo.

Trước hết xem dashboard "RustPilot", sau đó xem log:

```sh
kubectl logs deploy/rustpilot-server --since=30m
kubectl logs -l app.kubernetes.io/component=worker --since=30m --prefix
```

## Worker chết giữa chừng (OOM, node hỏng, kill)

Cụm tự xử lý, không cần làm gì:

1. Lease của worker chết hết hạn sau 30 giây.
2. JetStream giao lại job đó cho worker khác sau tối đa 30 giây (ACK_WAIT).
3. Worker mới chạy tiếp từ checkpoint của bước cuối.
4. Model được báo là tiến trình đã chuyển sang máy khác. Hành động đang dở được báo là "có thể đã hoặc chưa có hiệu lực".

Thường task im lặng dưới 60 giây. Load test: 50 task, lâu nhất 40 giây.

Một task được giao tối đa `--max-attempts` lần (mặc định 3). Quá số đó thì nó kết thúc với lỗi `Interrupted`, kèm lý do. Đây là để một trang làm Chrome crash liên tục không kéo theo cả cụm.

Nếu worker bị **OOM** lặp lại:

- tăng `worker.resources.limits.memory`, hoặc giảm `worker.slots`;
- xem panel "Browser memory per worker".

## RustPilotQueueStuck, RustPilotNoWorkers

Task chờ trong hàng đợi mà không có task nào kết thúc. Kiểm tra theo thứ tự:

1. **Worker có chạy không?**

   ```sh
   kubectl get pods -l app.kubernetes.io/component=worker
   ```

   - Pod `CrashLoopBackOff`: xem log. Lỗi hay gặp:
     - sai `RP_NATS_URL` hay credentials;
     - `RP_CHECKPOINT_KEY` không đúng định dạng (phải là 32 byte base64);
     - cấu hình LLM lỗi.
   - Pod `Pending`: cụm hết tài nguyên.
2. **Worker có nối được NATS không?** `rustpilot_workers` trên server đếm worker còn gửi heartbeat. Bằng 0 trong khi pod vẫn chạy thì kiểm tra:
   - NetworkPolicy (`networkPolicy.natsSelector` phải khớp label của pod NATS);
   - quyền của user NATS (xem mục 2 của [cluster.md](cluster.md)).
3. **KEDA có scale không?**

   ```sh
   kubectl describe scaledobject rustpilot-worker
   ```

   KEDA cần tới được `nats.monitoringEndpoint` (cổng 8222), và `nats.account` phải đúng.
4. **Chrome có mở được không?** Log có `could not open a browser`: worker trả job lại hàng đợi sau 10 giây. Lỗi hay gặp:
   - thiếu seccomp hoặc user namespace (`No usable sandbox`, xem [cluster.md](cluster.md#sandbox-của-chrome));
   - `/dev/shm` quá nhỏ.

## RustPilotTaskFailureRate

Xem lý do thất bại:

```sh
curl -s -H "Authorization: Bearer $TOKEN" "https://…/api/v1/tasks?status=failed&limit=50" \
  | jq -r '.tasks[] | .failure.kind' | sort | uniq -c
```

| `kind` | Thường do | Làm gì |
|---|---|---|
| `llm_error` | Credential sai hoặc hết hạn, model quá tải, mạng tới API | Kiểm tra `ANTHROPIC_API_KEY` trong Secret; xem lỗi chi tiết trong `failure.detail` |
| `browser_crashed` | Thiếu RAM, `/dev/shm`, seccomp | Như mục OOM ở trên |
| `interrupted` | Task chuyển worker quá `max-attempts` lần; mất trạng thái trong NATS; coordinator khởi động lại với task research | `failure.detail` ghi rõ lý do |
| `step_budget_exceeded`, `time_budget_exceeded`, `cost_budget_exceeded` | Task khó hơn giới hạn của nó | Không phải sự cố; xem lại giới hạn của task |
| `judge_rejected` | Judge cho rằng câu trả lời chưa đạt | Xem trace của task |

## RustPilotCostSpike

1. Panel "Cost per hour" và "Cache read share of input".
   - Tỷ lệ cache đột ngột giảm: có gì đó trong phần đầu prompt thay đổi giữa các lượt. Thường là cấu hình hay phiên bản mới; so với lần deploy gần nhất.
   - Tỷ lệ cache bình thường mà chi phí tăng: có nhiều task hơn, hoặc task dài hơn. Xem "Average steps per task".
2. Tìm task đắt nhất (`GET /api/v1/tasks`, sắp theo `cost_usd`). Task lặp lại một việc thì xem trace của nó.
3. Muốn chặn ngay: hạ `max_cost_usd` mặc định trong policy, hoặc scale worker về 0. Task đang chờ vẫn còn trong hàng đợi.

## RustPilotEventsLate

Event từ worker về server chậm hơn 300 ms (p95), nên giao diện cập nhật chậm. Kiểm tra:

- NATS: `nats server report jetstream`, xem đĩa và consumer `coordinator` có tồn đọng không;
- CPU của server;
- độ trễ ghi của Postgres.

Server ghi event theo lô; Postgres chậm thì cả lô chậm.

## RustPilotBrowserProcessesLeft

Worker rảnh ít nhất 30 phút mà vẫn giữ nhiều process con: có trang hoặc trình duyệt của task cũ chưa được đóng.

1. Lấy log của pod, ghi lại thời điểm.
2. Xoá pod. Kubernetes tạo pod mới; pod cũ không còn task nào để drain.
3. Mở issue kèm log.

## Server khởi động lại hoặc mất

- Task không dừng (xem [upgrade.md](upgrade.md)).
- Server lên lại thì theo dõi tiếp từng task chưa kết thúc.
- Task research đang chạy bị kết thúc với `Interrupted`, vì research chỉ chạy được trong một process.

Server không lên được:

- Lỗi `opening postgres://…`: Postgres hoặc `RP_DATABASE_URL` sai. Log đã che mật khẩu trong URL.
- Lỗi migration: có thể schema mới hơn binary (ai đó vừa rollback). Xem mục 6 của [backup.md](backup.md).

## NATS mất hoặc mất dữ liệu

Xem mục 4 của [backup.md](backup.md).

## Task kẹt ở `running` mà không có tiến triển

- Mở task trên giao diện để xem bước cuối.
- Nếu worker giữ task đó đã chết: task sẽ được chạy tiếp sau tối đa 30 giây.
- Nếu worker vẫn sống: model có thể đang đợi phản hồi lâu (Claude có thể suy nghĩ vài phút với task khó). Trace (`llm.turn`) cho biết lượt nào đang chạy.
- Muốn dừng thì huỷ task trên giao diện. Lệnh huỷ đi qua NATS tới worker trong vài giây.
