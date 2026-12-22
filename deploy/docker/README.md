# Chạy RustPilot trong Docker

Image gồm server RustPilot, giao diện web và Chromium của Debian bookworm.

```sh
# từ thư mục gốc của repo
export ANTHROPIC_API_KEY=…            # hoặc mount profile của `ant auth login`, xem compose.yaml
docker compose -f deploy/docker/compose.yaml build
docker compose -f deploy/docker/compose.yaml run --rm rustpilot user add admin --role admin --data-dir /data
docker compose -f deploy/docker/compose.yaml up -d
# http://127.0.0.1:7878
```

## Những gì được bật

| Thiết lập | Ở đâu | Lý do |
|---|---|---|
| User `rustpilot` (uid 10001), không phải root | `Dockerfile` | Chrome chạy được với sandbox của chính nó, không cần `--no-sandbox` |
| `cap_drop: ALL`, `no-new-privileges` | `compose.yaml` | Tiến trình không lấy thêm quyền được |
| `read_only: true`; `/tmp` và `$HOME` là tmpfs; dữ liệu ở volume `/data` | `compose.yaml` | Chỉ thư mục làm việc ghi được. Profile Chrome tạm nằm trong `/tmp` và mất khi container dừng |
| `shm_size: 1gb` | `compose.yaml` | Renderer của Chrome dùng `/dev/shm`; với 64 MB mặc định của Docker, tab sẽ crash |
| `seccomp=chrome-seccomp.json` | `compose.yaml` | Xem dưới đây |
| `pids_limit`, `mem_limit` | `compose.yaml` | Một trang không thể làm cạn tài nguyên của máy |
| Cổng chỉ mở trên `127.0.0.1` | `compose.yaml` | Máy khác muốn truy cập thì đặt reverse proxy có HTTPS phía trước và thêm `--trust-proxy` |

## Seccomp và sandbox của Chrome

Sandbox namespace của Chrome cần tạo user namespace (`clone`/`unshare` với `CLONE_NEWUSER`). Profile seccomp mặc định của Docker chặn các lời gọi đó, nên người ta hay tắt sandbox của Chrome; RustPilot thì không tắt. `chrome-seccomp.json` cho phép mọi system call, trừ 53 lời gọi mà trình duyệt không bao giờ cần và có thể dùng để chạm vào kernel hay tiến trình khác:

- nạp module và kexec;
- mount;
- keyring;
- `bpf`, `perf_event_open`;
- `ptrace` và `process_vm_*`;
- đổi đồng hồ, đổi hostname;
- swap, reboot.

Bên trong, Chrome tự đặt thêm bộ lọc seccomp-bpf chặt hơn cho từng tiến trình renderer.

Profile này là danh sách chặn (denylist). Nó dễ bảo trì hơn danh sách cho phép (allowlist) nhưng lỏng hơn. Nếu cần chặt hơn, lấy [profile mặc định của Docker](https://github.com/moby/moby/blob/master/profiles/seccomp/default.json) rồi thêm `clone`, `clone3`, `unshare`, `setns`, `chroot` vào danh sách cho phép.

Máy chủ cũng phải cho phép user namespace không đặc quyền:

- Ubuntu 23.10 trở lên chặn bằng AppArmor: `sysctl kernel.apparmor_restrict_unprivileged_userns`, nếu là 1 thì cần profile AppArmor cho container hoặc đặt về 0;
- Debian cũ: `sysctl kernel.unprivileged_userns_clone=1`.

Kiểm tra sau khi chạy:

```sh
docker compose -f deploy/docker/compose.yaml exec rustpilot rustpilot doctor
```

Nếu Chrome không khởi động được, log có dòng `No usable sandbox`. **Đừng** sửa bằng `RP_CHROME_NO_SANDBOX=1` trong môi trường thật. Hãy sửa cấu hình máy chủ như trên.

## Credential và secret

- `ANTHROPIC_API_KEY` và `RP_VAULT_PASSPHRASE` được truyền từ môi trường của máy chủ. Đừng ghi chúng vào `compose.yaml` hay file `.env` nằm trong repo.
- Kho secret (`rustpilot secret set … --vault /data/secrets.vault`) nằm trong volume. Khi chạy server, thêm `--vault /data/secrets.vault` vào `command`.

## Chưa kiểm chứng

Image và profile seccomp được viết ở Phase 4 nhưng chưa build và chạy thử: máy phát triển (WSL) không có Docker. Cần chạy thử trên máy có Docker trước khi dùng thật.
