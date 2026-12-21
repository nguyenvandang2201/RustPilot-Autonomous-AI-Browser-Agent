# Spike Phase 0

Hai chương trình này kiểm chứng giả định trước khi viết code sản phẩm. Đây không phải code sản phẩm; Phase 1 thay chúng bằng `rp-browser` và `rp-llm`. Kết quả ghi ở `docs/reports/phase-0.md`.

## `spike-cdp`: điều khiển Chrome qua CDP

Spike gồm hai phần:

1. **Năng lực** (trang test cục bộ dạng `data:` URL):
   - context riêng;
   - navigate;
   - AX tree và DOMSnapshot;
   - screenshot JPEG/PNG 1280×800;
   - click chuột và gõ tiếng Việt;
   - screencast;
   - sự kiện dialog, tab mới, download.
2. **Đo đạc trên site thật:**
   - thời gian load, AX tree, DOMSnapshot và screenshot;
   - số node;
   - token ước tính của observation;
   - RAM mỗi context (chỉ trên Linux).

```sh
# Chrome for Testing: https://googlechromelabs.github.io/chrome-for-testing/
cargo run -p spike-cdp --release -- --chrome /đường/dẫn/chrome
# Chạy bằng root (Docker/WSL) hoặc trên CI:
cargo run -p spike-cdp --release -- --chrome /đường/dẫn/chrome --no-sandbox
# Chỉ kiểm tra năng lực, không truy cập site thật:
cargo run -p spike-cdp --release -- --chrome /đường/dẫn/chrome --no-sites
# Site tự chọn:
cargo run -p spike-cdp --release -- --chrome ... --sites https://example.com --sites https://vnexpress.net
```

`--chrome` và `--no-sandbox` cũng đọc được từ biến `RP_CHROME_PATH` và `RP_CHROME_NO_SANDBOX`. Báo cáo được ghi vào `spikes/cdp/out/report.md` và `report.json` (thư mục này bị `.gitignore`). Mỗi lần chạy dùng một profile Chrome tạm và xoá profile khi kết thúc.

Phần năng lực còn có dạng test, mặc định bị bỏ qua vì cần Chrome:

```sh
RP_CHROME_PATH=/đường/dẫn/chrome cargo test -p spike-cdp -- --ignored
```

## `spike-llm`: một vòng browser toolset qua SDK `anthropic`

Mặc định spike chạy với **mock HTTP của SDK**: không cần API key và không tốn tiền. Mock đóng vai Claude và trả 4 lượt dạng stream:

- `navigate` và `read_page`;
- click vào ref cũ (bị lỗi, lệnh sau bị bỏ qua);
- click đúng ref;
- câu trả lời cuối.

Một trình duyệt giả thực thi các lệnh. Sau đó spike kiểm tra từng request body theo hợp đồng của `browser_toolset_20260801` (xem ADR-002).

```sh
cargo run -p spike-llm
cargo test -p spike-llm
```

### Chạy với API thật

Cách này gửi request thật tới Claude (`claude-opus-5-5`) và tốn vài cent. Trình duyệt vẫn là bản giả, nên lần chạy này chỉ kiểm chứng giao thức: API nhận request mà không trả 400, và model gọi đúng các member.

```sh
ant auth login        # hoặc: export ANTHROPIC_API_KEY=...
cargo run -p spike-llm -- --live
cargo run -p spike-llm -- --live --task "Open example.com and tell me the page title." --max-turns 4
```

Tiêu chí đạt: không có lỗi 400, có ít nhất một lượt `stop=ToolUse` và chương trình kết thúc bằng `final answer: ...`. Dòng `turn N:` in `input`, `cache_read`, `cache_write` và `output` token của từng lượt. Spike bật auto-caching (`cache_control` ở cấp request). Nếu tiền tố đủ dài so với ngưỡng cache tối thiểu của model, `cache_read` sẽ lớn hơn 0 từ lượt 2. Nếu vẫn bằng 0 dù tiền tố dài, đó là dấu hiệu lịch sử đã bị sửa (ADR-003).

Đừng dán API key vào lệnh rồi lưu vào lịch sử shell hay commit. Dùng `ant auth login` khi có thể.
