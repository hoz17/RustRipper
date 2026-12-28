# RustRipper

[English](README.md) | **Tiếng Việt**

RustRipper mở game Unity, cho xem các file bên trong ngay trong ứng dụng và xuất chúng ra thư mục. Ứng dụng viết bằng Rust, có cửa sổ riêng, không dùng trang web.

> **Đang phát triển.** Code được khôi phục có thể sai ngay cả ở những chỗ không có đánh dấu thiếu.

## Cài đặt

Tải file hợp với máy ở trang [releases](https://github.com/hoz17/RustRipper/releases), giải nén rồi mở `RustRipper`. Không cần cài thêm gì.

| File | Máy |
|---|---|
| `RustRipper-<phiên bản>.zip` | Windows 10 hoặc 11, x64. Đa số máy dùng bản này |
| `RustRipper-<phiên bản>-windows-x86.zip` | Windows 10 32-bit. Game có hơn 2,6 GB file thì cần bản x64 |
| `RustRipper-<phiên bản>-windows-arm64.zip` | Windows 11 trên chip ARM. Bản này chưa được thử trên máy thật |
| `RustRipper-<phiên bản>-macos-arm64.zip` | macOS trên Apple Silicon |

File chưa được ký số nên hệ điều hành có thể cảnh báo ở lần mở đầu tiên. Nếu macOS không cho mở, chạy `xattr -dr com.apple.quarantine RustRipper.app` trong thư mục chứa app.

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

Để tìm file, gõ một phần đường dẫn vào ô phía trên cây. Nút hình phễu cạnh ô này lọc theo loại file, ví dụ chỉ hiện âm thanh và texture. Có thể chọn nhiều loại và dùng cùng lúc với ô tìm. Khi đang lọc, cây chỉ hiện các thư mục có file phù hợp, và cửa sổ xuất chọn sẵn đúng các loại đó.

| File | Hiển thị |
|---|---|
| Script, shader, văn bản | Code có tô màu và số dòng |
| Texture, sprite | Ảnh, chọn được từng kênh màu |
| Âm thanh | Dạng sóng và nút phát |
| Video | Phát video (chỉ trên Windows) |
| Mesh, prefab, scene | Khung nhìn 3D; prefab và scene có thêm cây đối tượng |
| Prefab và scene có UI | Thẻ *Giao diện* vẽ màn hình như trong game: ảnh, chữ, bố cục, mặt nạ. Phần do script hoặc hiệu ứng tạo ra lúc chạy thì không có |
| Asset khác | Nội dung dạng văn bản sẽ được ghi vào project |

### Phím tắt

| Phím | Tác dụng |
|---|---|
| Ctrl+O | Mở file |
| Ctrl+Shift+O | Mở thư mục |
| Ctrl+E | Xuất toàn bộ project |
| Ctrl+P | Tìm file |
| Ctrl+, | Mở cài đặt |
| Ctrl++, Ctrl+-, Ctrl+0 | Đổi cỡ giao diện |
| Alt+Trái, Alt+Phải | File trước, file sau (dùng được cả nút bên của chuột) |
| Mũi tên, Page Up, Page Down, Home, End, Enter | Di chuyển trong cây thư mục |
| Ctrl+F | Tìm trong file. Enter và Shift+Enter để đến kết quả sau và trước, Esc để đóng. |
| Ctrl+A, Ctrl+C | Chọn hết và chép các dòng |
| Phím cách | Phát hoặc dừng âm thanh, video |

**Ảnh:** lăn chuột để phóng to, kéo để di chuyển, nhấp đúp để vừa khung.
**3D:** kéo để xoay, kéo chuột phải để di chuyển, lăn chuột để phóng to.

Phía trên cửa sổ có nút đổi ngôn ngữ (Anh, Việt) và đổi giao diện sáng hoặc tối.

## Cửa sổ cài đặt

Bấm nút bánh răng ở góc trên bên phải, hoặc Ctrl+,. Mọi thay đổi có hiệu lực ngay và được lưu lại.

| Trang | Có thể chỉnh |
|---|---|
| Chung | Ngôn ngữ, sáng hoặc tối, cỡ giao diện, mở lại game gần nhất khi khởi động, số nhân CPU, danh sách game gần đây |
| Xem file | Cỡ chữ của code, số dòng, tự phát âm thanh và video khi chọn, lặp lại, âm lượng, lưới của model 3D |
| Mở game | Mức độ tạo script, thư mục cho asset của bundle, phiên bản Unity cho file không ghi phiên bản |
| Xuất file | Định dạng texture và âm thanh, file `.meta`, xuất thêm sprite dạng PNG và mesh dạng OBJ, thư mục, các loại file được chọn sẵn |
| Cập nhật | Bật tắt việc kiểm tra bản mới khi mở app, kiểm tra ngay, cài bản mới |
| Giới thiệu | Phiên bản, mã nguồn, thư mục chứa file cài đặt |

Trang **Mở game** quyết định project gồm những gì, nên chỉ áp dụng cho lần mở game tiếp theo. Nếu đang mở game, trang này có nút **Mở lại game**.

| Script | Kết quả |
|---|---|
| Có code | Decompile code của method |
| Chỉ khai báo | Có class và thành viên, không có code. Unity vẫn gắn được script vào object. |
| Không có script | Scene và prefab giữ nguyên tham chiếu, nhưng script sẽ bị báo thiếu trong Unity |

### Cập nhật

Khi bạn mở app, app hỏi GitHub một lần xem có bản mới không. Nếu có, góc trên bên phải hiện nút **Có bản mới**. Bản mới chỉ được tải khi bạn bấm **Cập nhật**, sau đó app đối chiếu mã SHA-256 rồi thay file chương trình. App không tự khởi động lại, và không có gì chạy sau khi bạn đóng cửa sổ.

Tắt **Kiểm tra khi mở app** thì app không kết nối mạng, trừ khi bạn bấm **Kiểm tra ngay**. App chỉ gửi tên RustRipper, không gửi thông tin về máy hay game.

File cài đặt là `%APPDATA%\RustRipper\settings.json`. Dòng lệnh không dùng file này mà có các tùy chọn riêng.

## Xuất ra thư mục

Nút **Xuất…** ghi toàn bộ project. Muốn xuất một phần, bấm chuột phải vào file hoặc thư mục trong cây. Trong cửa sổ xuất bạn cũng bỏ chọn được từng loại file.

Thư mục xuất ra có cấu trúc của project Unity: `Assets`, `Packages`, `ProjectSettings`. File trùng tên sẽ bị ghi đè, file khác được giữ nguyên.

| Asset | Định dạng |
|---|---|
| Texture | PNG, hoặc TGA, BMP, JPEG nếu chọn trong cài đặt |
| Sprite | `.asset`, trỏ tới texture |
| Âm thanh | OGG, WAV hoặc MP3, tùy cách game lưu, hoặc luôn là WAV nếu chọn trong cài đặt |
| Video, font, văn bản | Dữ liệu gốc |
| Mesh, material, prefab, scene, asset khác | Định dạng văn bản của Unity |
| Script | C#, mỗi assembly có một file `.asmdef` |
| Shader | HLSL được decompile từ chương trình Vulkan, OpenGL (game Android), Direct3D 11 (đa số game Windows) hoặc Metal (game iOS). Mục *Biến thể shader* trong cài đặt chọn số biến thể cho mỗi pass |

Trong cài đặt có thể xuất thêm từng sprite dạng PNG và từng mesh dạng OBJ cho các phần mềm khác. Chúng nằm trong thư mục `Extra` cạnh `Assets`, nên Unity không import.

### Script compile được

Unity không chạy script nào khi còn một lỗi compile. Vì vậy sau khi xuất toàn bộ script, ứng dụng compile thử chúng bằng Unity Editor trên máy bạn. Việc này mất khoảng nửa phút và chỉ chạy trong lúc xuất.

- Câu lệnh bị lỗi được chuyển thành comment, phần còn lại của method giữ nguyên. Nếu vẫn chưa hết lỗi thì cả thân method mới thành comment và ném exception.
- Cửa sổ xuất cho biết đã sửa bao nhiêu chỗ. Tìm `Does not compile` để xem các chỗ đó.
- Chỉ script của chính lần xuất đó bị sửa, các file khác trong thư mục giữ nguyên.
- Editor cài bằng Unity Hub được tự tìm thấy, ưu tiên đúng phiên bản của game rồi đến bản mới hơn gần nhất. Có thể chọn editor khác trong cài đặt hoặc bằng `--editor`. Tính năng này mới thử với Unity 6000.3. Editor phải có hai thư mục `DotNetSdkRoslyn` và `NetCoreRuntime` trong `Editor/Data`, các bản cũ không có.
- Chưa sửa được lỗi ở phần khai báo, ví dụ khi game bị làm rối tên khiến một field và một method trùng tên. Cửa sổ xuất liệt kê các lỗi còn lại.
- Nếu máy không có Unity, hoặc bạn tắt trong cài đặt (`--check no`), script được ghi nguyên như khi đọc được.

Dùng bằng dòng lệnh:

```
rustripper-cli list <game>
rustripper-cli show <game> --file <đường dẫn trong project>
rustripper-cli export <game> --output <thư mục> [--only <chữ có trong đường dẫn>]
```

| Tùy chọn | Giá trị, giá trị đầu là mặc định |
|---|---|
| `--scripts` | `full`, `declarations`, `none` |
| `--folders` | `original`, `types` |
| `--unity` | Phiên bản cho file không ghi phiên bản, ví dụ `2022.3.0f1` |
| `--images` | `png`, `tga`, `bmp`, `jpg` |
| `--sounds` | `original`, `wav` |
| `--meta` | `yes`, `no` |
| `--sprite-images` | `no`, `yes` |
| `--mesh-models` | `no`, `yes` |
| `--check` | `yes`, `no`: có compile thử script hay không |
| `--editor` | Thư mục Unity Editor, nếu Unity Hub không biết |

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
| Script của game Mono | Dùng được, compile không lỗi nếu máy có Unity và game không bị làm rối tên |
| Script của game IL2CPP ARM64 | Đọc được phần lớn, compile không lỗi nếu máy có Unity và game không bị làm rối tên. Code vẫn có thể khác bản gốc |
| Script của game IL2CPP khác | Chỉ có khai báo |
| Shader có chương trình Vulkan, OpenGL, Direct3D 11 hoặc Metal | Đọc được, mỗi từ khóa một biến thể (hoặc tất cả). Toàn bộ shader của ba game đã thử đều biên dịch được trong Unity 6 |
| Shader game iOS đã biên dịch sẵn bằng công cụ của Apple | Chỉ có khung (chưa gặp game nào như vậy) |
| Animation clip, animator controller | Xuất đúng định dạng của Unity Editor, đã so với file gốc nhưng chưa mở thử trong Editor. Trong app chỉ xem được dạng chữ |
| Xem trước prefab giao diện (UI) | Dùng được với UI dạng Canvas (uGUI, TextMesh Pro). UI Toolkit và hiệu ứng hạt thì chưa |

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
