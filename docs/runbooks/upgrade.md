# Nâng cấp không gián đoạn

Mục tiêu: nâng cấp mà task đang chạy không bị dừng hay mất.

Trước khi nâng cấp, đọc mục của bản mới trong `CHANGELOG.md`. Phải làm khác các bước dưới đây nếu bản mới:

- đổi schema database (ghi "schema N");
- đổi định dạng tin nhắn giữa server và worker (ghi "wire");
- đổi định dạng checkpoint.

## Thứ tự

1. **Sao lưu database** ([backup.md](backup.md)).
2. **Nâng cấp server trước.** Một server mới đọc được tin nhắn của worker cũ; ngược lại thì không chắc.
3. **Nâng cấp worker** theo kiểu rolling, từng pod một.

Với Helm thì chỉ cần:

```sh
helm upgrade rustpilot oci://ghcr.io/<owner>/charts/rustpilot --version 1.0.1 --reuse-values
```

Chart tự làm đúng thứ tự trên: server dùng `Recreate`, worker dùng `RollingUpdate` với `maxUnavailable: 0`.

## Server (coordinator)

Server dừng vài giây; giao diện web và API không dùng được trong lúc đó. Task **không** dừng:

- Worker vẫn chạy. Event của chúng nằm chờ trong stream `EVENTS` của NATS và được server mới nhận khi nó lên.
- Server mới đọc danh sách task chưa kết thúc từ database và theo dõi tiếp từng task.
- Lệnh tạm dừng hay huỷ gửi trước khi server dừng vẫn còn, vì nằm trong KV `control` của NATS.
- **Yêu cầu duyệt hành động:**
  - Yêu cầu gửi trong lúc không có server nào được worker gửi lại mỗi 2 giây, đến khi có server hoặc hết thời gian chờ duyệt (`RP_APPROVAL_TIMEOUT`).
  - Yêu cầu đã hiện trên giao diện của server cũ thì mất cùng server đó. Worker chờ hết thời gian rồi coi hành động là bị từ chối. Model được báo lý do và có thể đề xuất lại; lần đề xuất lại sẽ hiện trên server mới.
  - Vì vậy nên nâng cấp lúc không có ai đang chờ duyệt.

Schema database:

- Server tự chạy migration khi khởi động.
- Bản cũ từ chối khởi động trên schema mới hơn nó (báo thiếu migration), nên không chạy hai bản khác schema cùng lúc. Chart dùng `Recreate` cho server vì lý do này.
- Muốn quay về bản cũ thì xem mục 6 của [backup.md](backup.md).

## Worker (drain)

Khi nhận SIGTERM (Kubernetes gửi lúc xoá pod), worker:

1. Thôi nhận job mới; `/readyz` trả 503.
2. Cho các task đang chạy `RP_DRAIN_GRACE` giây (mặc định 120) để kết thúc.
3. Với task chưa xong:
   - gửi hết event còn trong bộ đệm;
   - lưu checkpoint;
   - trả lease;
   - đưa job lại vào hàng đợi.

   Worker khác lấy job và chạy tiếp từ checkpoint: mở lại các tab, cookie và localStorage, rồi tiếp tục hội thoại với model. Hành động đang chạy dở được báo cho model là "có thể đã hoặc chưa có hiệu lực". Hành động cần duyệt phải được duyệt lại.
4. Thoát.

`terminationGracePeriodSeconds` của chart là `drainGraceSecs` + 30, để bước 3 có thời gian chạy.

- Đặt `drainGraceSecs` theo độ dài task thường gặp. Đặt dài thì ít task phải chuyển, nhưng nâng cấp lâu hơn.
- Task bị chuyển thường im lặng dưới 60 giây. Load test: 50 task chuyển worker, lâu nhất 40 giây.

Kiểm tra trong lúc nâng cấp:

```sh
kubectl rollout status deploy/rustpilot-worker
curl -s -H "Authorization: Bearer $TOKEN" https://rustpilot.example/api/v1/metrics \
  | grep -E 'rustpilot_(workers|workers_draining|queue_pending)'
```

Dashboard có panel "Worker slots" và "Queue". Hàng đợi có thể tăng một chút rồi giảm lại.

## Đổi khoá checkpoint

Checkpoint mã hoá bằng khoá cũ không đọc được bằng khoá mới. Các bước:

1. Scale worker về 0. Task đang chạy được drain về hàng đợi, kèm checkpoint mã hoá bằng khoá cũ.
2. Chờ đến khi hàng đợi không còn task nào đang chạy (`rustpilot_queue_taken 0`).
3. Đổi `RP_CHECKPOINT_KEY` trong Secret.
4. Scale worker lên lại.

Task có checkpoint mã hoá bằng khoá cũ sẽ kết thúc với lỗi "its checkpoint cannot be read". Muốn tránh thì đổi khoá vào lúc không có task nào đang chạy.

## Nâng cấp NATS

Với NATS 3 node: nâng cấp từng node một, như hướng dẫn của NATS. Server và worker tự kết nối lại.

Với NATS 1 node: nó dừng bao lâu thì cụm dừng bấy lâu.

- Worker không gửi được event nên thử lại tới 5 phút, rồi task đó mất event.
- Lease hết hạn sau 30 giây. Khi NATS lên lại, task được chạy tiếp từ checkpoint.

Nên dùng 3 node cho môi trường thật.
