# RustRipper

[English](README.md) | **Tiếng Việt**

RustRipper mở game Unity, cho xem các file bên trong ngay trong ứng dụng và xuất chúng ra thư mục. Ứng dụng viết bằng Rust, có cửa sổ riêng, không dùng trang web.

> **Đang phát triển.** Code được khôi phục có thể sai ngay cả ở những chỗ không có đánh dấu thiếu.

## Cài đặt

Tải file zip cho Windows x64 ở trang [releases](https://github.com/hoz17/RustRipper/releases), giải nén rồi mở `RustRipper.exe`. Không cần cài thêm gì. File chưa được ký số nên Windows có thể cảnh báo ở lần mở đầu tiên.

## Mở game

Kéo game vào cửa sổ, hoặc dùng nút **Mở thư mục…** / **Mở file…**, hoặc chạy `RustRipper.exe <đường dẫn>`.

| Loại | Ghi chú |
|---|---|
| Thư mục game | Thư mục chứa file chạy của game, hoặc thư mục `_Data` |
| APK, XAPK, OBB, IPA | Không cần giải nén. Game chia thành nhiều file thì mở tất cả cùng lúc. |
| Asset bundle | Nén bằng LZMA, LZ4, Zstandard, gzip hoặc Brotli |
| File asset | `.assets`, `level0`, `globalgamemanagers`… |

Nếu không đọc được script, ví dụ vì `global-metadata.dat` bị mã hóa, bạn vẫn dùng được các asset. Cửa sổ sẽ hiện lý do.

## Xem file

Bên trái là cây thư mục của project Unity, giống trang duyệt file của git. Bên phải là nội dung file đang chọn.

| File | Hiển thị |
|---|---|
| Script, shader, văn bản | Code có tô màu và số dòng |
| Texture, sprite | Ảnh, chọn được từng kênh màu |
| Âm thanh | Dạng sóng và nút phát |
| Video | Phát video (chỉ trên Windows) |
| Mesh, prefab, scene | Khung nhìn 3D; prefab và scene có thêm cây đối tượng |
| Asset khác | Nội dung dạng văn bản sẽ được ghi vào project |

### Phím tắt

| Phím | Tác dụng |
|---|---|
| Ctrl+O | Mở file |
| Ctrl+Shift+O | Mở thư mục |
| Ctrl+E | Xuất toàn bộ project |
| Ctrl+P | Tìm file |
| Alt+Trái, Alt+Phải | File trước, file sau (dùng được cả nút bên của chuột) |
| Mũi tên, Page Up, Page Down, Home, End, Enter | Di chuyển trong cây thư mục |
| Ctrl+F | Tìm trong file. Enter và Shift+Enter để đến kết quả sau và trước, Esc để đóng. |
| Ctrl+A, Ctrl+C | Chọn hết và chép các dòng |
| Phím cách | Phát hoặc dừng âm thanh, video |

**Ảnh:** lăn chuột để phóng to, kéo để di chuyển, nhấp đúp để vừa khung.
**3D:** kéo để xoay, kéo chuột phải để di chuyển, lăn chuột để phóng to.

Phía trên cửa sổ có nút đổi ngôn ngữ (Anh, Việt) và đổi giao diện sáng hoặc tối.

## Xuất ra thư mục

Nút **Xuất…** ghi toàn bộ project. Muốn xuất một phần, bấm chuột phải vào file hoặc thư mục trong cây. Trong cửa sổ xuất bạn cũng bỏ chọn được từng loại file.

Thư mục xuất ra có cấu trúc của project Unity: `Assets`, `Packages`, `ProjectSettings`. File trùng tên sẽ bị ghi đè, file khác được giữ nguyên.

| Asset | Định dạng |
|---|---|
| Texture | PNG |
| Sprite | `.asset`, trỏ tới texture |
| Âm thanh | OGG, WAV hoặc MP3, tùy cách game lưu |
| Video, font, văn bản | Dữ liệu gốc |
| Mesh, material, prefab, scene, asset khác | Định dạng văn bản của Unity |
| Script | C#, mỗi assembly có một file `.asmdef` |
| Shader | Chỉ có khung và các thuộc tính |

Dùng bằng dòng lệnh:

```
rustripper-cli list <game>
rustripper-cli show <game> --file <đường dẫn trong project>
rustripper-cli export <game> --output <thư mục> [--only <chữ có trong đường dẫn>]
```

## Đọc code được khôi phục

Script của game Mono lấy từ code .NET nên rất gần bản gốc. Script của game IL2CPP được khôi phục từ mã máy ARM64, nơi còn lại ít thông tin hơn:

- `/* a value which is not known */ default(int)` là chỗ không đọc được, kèm lý do. Phần còn lại của method là code thật.
- `// The code is missing.` nằm trong các method không có code. Game IL2CPP không phải ARM64 thì mọi method đều như vậy.
- Tên biến cục bộ do ứng dụng tự đặt, vì game không lưu chúng.
- Code mà trình biên dịch chép vào method khác, nếu không nhận ra được, sẽ hiện ngay tại đó. Khi ấy nó có thể dùng thành viên `private` của lớp khác và không compile được.

**Code không có đánh dấu vẫn có thể sai.** Hãy đối chiếu với hành vi thật của game trước khi dùng.

## Tình trạng

| Phần | Tình trạng |
|---|---|
| Đọc game, ảnh, âm thanh, video, model, prefab, scene | Dùng được |
| Script của game Mono | Dùng được, còn ít lỗi compile |
| Script của game IL2CPP ARM64 | Đọc được phần lớn, chưa hết lỗi |
| Script của game IL2CPP khác | Chỉ có khai báo |
| Shader | Chỉ có khung |
| Animation | Có xuất ra, nhưng Unity Editor chưa dùng được |
| Xem trước prefab giao diện (UI) | Chưa có |

Số liệu đo và danh sách lỗi đã biết nằm trong [docs/status.md](docs/status.md).

## Tài liệu kỹ thuật (tiếng Anh)

| File | Nội dung |
|---|---|
| [docs/architecture.md](docs/architecture.md) | Các crate, đường đi của dữ liệu và lý do thiết kế như vậy |
| [docs/decompiler.md](docs/decompiler.md) | Cách biến code .NET và ARM64 thành C# |
| [docs/development.md](docs/development.md) | Build, test, công cụ tìm lỗi, cách phát hành |
| [docs/status.md](docs/status.md) | Tình trạng, số liệu, lỗi đã biết, việc tiếp theo |

## Giấy phép

GPL v3, xem [LICENSE.md](LICENSE.md). RustRipper được chuyển từ [AssetRipper](https://github.com/AssetRipper/AssetRipper) sang Rust và không liên kết với dự án đó. Ghi công các dự án khác nằm trong [THIRD_PARTY.md](THIRD_PARTY.md).

Chỉ dùng RustRipper với những game mà bạn được phép đọc file.
