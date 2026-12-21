# ADR-001: Thư viện CDP client

- **Trạng thái:** Đề xuất (chờ chủ repo duyệt)
- **Ngày:** 2026-12-21
- **Liên quan:** IMPLEMENTATION_PLAN.md mục 5 (Lựa chọn công nghệ), Phase 0 việc 3 và 5; báo cáo `docs/reports/phase-0.md`

## Bối cảnh

RustPilot điều khiển Chrome qua Chrome DevTools Protocol (CDP). Lớp này nằm dưới mọi bước của agent, nên thư viện được chọn phải đạt ba yêu cầu:

1. Sinh kiểu dữ liệu từ protocol mới, vì cần AX tree, DOMSnapshot, screencast, sự kiện download và tab mới.
2. Chạy async trên tokio với nhiều page và context song song.
3. Còn được bảo trì.

Có hai ứng viên chung API gốc:

| | `chromey` (fork của spider-rs) | `chromiumoxide` (upstream) |
|---|---|---|
| Phiên bản mới nhất | 3.0.0 (2026-11-20) | 0.9.1 (2026-02-25) |
| Số release trong 2026 | ≥ 40 | 2 |
| Revision CDP được sinh | 1581282 | 1566079 |
| Issue mở trên GitHub | 1 (cộng 3 PR) | 48 (71 issue và PR); 16 issue mở nhắc tới hang/deadlock/timeout |
| Commit gần nhất | 2026-11 | 2026-04 |
| Lượt tải gần đây (crates.io) | ~46 nghìn | ~2,7 triệu |
| Giấy phép | MIT OR Apache-2.0 | MIT OR Apache-2.0 |

Số liệu lấy từ crates.io và GitHub API ngày 2026-12-21.

## Spike (Phase 0)

`spikes/cdp` chạy trên `chromey` 3.0.0 với Chrome for Testing 159.0.8154.112. Kết quả: **9/9 kiểm tra năng lực đạt** và đo được **9/10 site**. BBC từ chối kết nối từ mạng thử nghiệm, không phải lỗi thư viện. Chi tiết ở `docs/reports/phase-0.md`.

Những điểm học được, cần mang vào `rp-browser`:

- **Tên thư viện đã đổi.** Từ 3.0, crate expose tên `chromey` (`use chromey::...`), không còn `chromiumoxide`. Plan mục 5 ghi "tên thư viện vẫn là `chromiumoxide`" là đã lỗi thời. Hệ quả: đổi qua lại giữa fork và upstream không còn là chuyện chỉ sửa `Cargo.toml`. Vì vậy mọi `use chromey::...` phải nằm gọn trong adapter `rp-browser` và không lộ ra ngoài crate này.
- **Profile mặc định không an toàn.** Nếu không truyền `user_data_dir`, chromey dùng thư mục cố định `<temp>/chromey-runner`, dùng chung giữa các lần chạy và không bao giờ bị xoá. Cookie và phiên đăng nhập vì thế có thể lọt từ lần chạy này sang lần sau. Mỗi phiên phải tạo profile riêng và xoá khi đóng (spike làm việc này trong `Session::shutdown`).
- **Dialog chặn input.** `alert()` khiến `Input.dispatchMouseEvent` không trả về cho tới khi dialog được xử lý. Executor phải chạy lệnh input song song với listener `Page.javascriptDialogOpening`. Không được chờ lệnh click xong rồi mới xử lý dialog.
- **Cách viết params.** Kiểu params sinh ra có field public dạng `Option`. Dùng `T::new(bắt buộc)` hoặc struct literal kèm `..T::default()`, vì clippy cấm gán field sau `default()`.
- **Download theo context.** `Browser.setDownloadBehavior` cần `browser_context_id`, và `Page` không cung cấp id này. Executor phải tự giữ id của context mà nó đã tạo.
- **Lỗi khi gọi CDP.** Lỗi request timeout hiện ra dưới dạng `Request timed out.`. Cần map lỗi này về `rp-core` thành lỗi có kind riêng để agent quyết định retry.

## Quyết định

Dùng **`chromey` 3.x**, ghim minor qua `Cargo.lock`, chỉ dùng bên trong `rp-browser`. Ngoài crate đó, code chỉ thấy trait `BrowserDriver` của RustPilot (plan mục 7.3).

Lý do:

- Fork phát hành dày, bám protocol mới hơn.
- Bug hang/deadlock đã sửa ở fork nhưng vẫn còn mở ở upstream (các PR #30, #31 xử lý đúng vấn đề listener và navigation treo).
- Upstream chỉ có 2 release trong 2026.

## Hệ quả

- **Rủi ro bus factor.** Fork chủ yếu do một tổ chức (spider-rs) duy trì và ít người dùng hơn hẳn upstream. Có hai cách giảm rủi ro:
  - trait `BrowserDriver` cách ly thư viện;
  - test tích hợp trên Chrome (`#[ignore]`, chạy ở job CI `browser`) bắt hồi quy khi nâng phiên bản.
- **Phương án dự phòng,** xếp theo mức độ ưu tiên:
  1. quay về upstream `chromiumoxide`, chủ yếu đổi `use` trong `rp-browser`;
  2. tự viết client CDP mỏng trên `tokio-tungstenite`, vẫn dùng kiểu sinh từ `chromey_cdp`.
- **Chi phí dependency.** `chromey` kéo nhiều dependency (SIMD JSON, cache HTTP ở dạng optional). Chỉ bật feature cần thiết. `cargo deny` theo dõi giấy phép và advisory.
- **Việc cần làm theo:** sửa câu về tên thư viện trong plan mục 5 (thuộc phạm vi PR Phase 0).
