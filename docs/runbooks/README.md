# Runbook vận hành

| Trang | Khi nào đọc |
|---|---|
| [cluster.md](cluster.md) | Cài đặt RustPilot dạng cụm: NATS, Postgres, S3, Helm, biến môi trường, giám sát |
| [upgrade.md](upgrade.md) | Nâng cấp server và worker mà không làm gián đoạn task; đổi khoá checkpoint |
| [backup.md](backup.md) | Sao lưu và khôi phục database và file; quay schema về bản cũ; khi mất NATS |
| [incidents.md](incidents.md) | Xử lý cảnh báo và sự cố thường gặp |

Chạy trên một máy, không có NATS: xem `README.md` và `deploy/docker/README.md`. Mục 1 của [backup.md](backup.md) cũng áp dụng cho trường hợp này.
