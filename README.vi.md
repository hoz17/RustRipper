<p align="center"><img src="assets/logo.svg" width="128" alt="Logo của RustRipper"></p>
<h1 align="center">RustRipper</h1>
<p align="center">Mở game Unity, xem các file bên trong ngay trong app và xuất thành project Unity.</p>
<p align="center"><a href="README.md">English</a> · <b>Tiếng Việt</b> · <a href="https://github.com/hoz17/RustRipper/releases">Tải về</a></p>

![Nhân vật của game mẫu dưới dạng model 3D](docs/images/vi/model.png)

Ứng dụng viết bằng Rust, có cửa sổ riêng, không dùng trang web.

> **Đang phát triển.** Code được khôi phục có thể sai ngay cả ở những chỗ không có đánh dấu thiếu.

## Hình ảnh

<table>
<tr>
<td width="50%"><img src="docs/images/vi/code.png" alt="Code C# lấy từ game IL2CPP"><br><sub>Code C# lấy từ game IL2CPP</sub></td>
<td width="50%"><img src="docs/images/vi/interface.png" alt="Giao diện dựng lại như trong game"><br><sub>Giao diện dựng lại như trong game</sub></td>
</tr>
<tr>
<td width="50%"><img src="docs/images/vi/scenery.png" alt="Prefab và scene dạng 3D"><br><sub>Prefab và scene dạng 3D</sub></td>
<td width="50%"><img src="docs/images/vi/texture.png" alt="Texture và sprite"><br><sub>Texture và sprite</sub></td>
</tr>
<tr>
<td width="50%"><img src="docs/images/vi/shader.png" alt="Shader thành HLSL đọc được"><br><sub>Shader thành HLSL đọc được</sub></td>
<td width="50%"><img src="docs/images/vi/sound.png" alt="Âm thanh"><br><sub>Âm thanh</sub></td>
</tr>
<tr>
<td width="50%"><img src="docs/images/vi/export.png" alt="Xuất cả project hoặc một phần"><br><sub>Xuất cả project hoặc một phần</sub></td>
<td width="50%"><img src="docs/images/vi/settings.png" alt="Cài đặt, ở giao diện sáng"><br><sub>Cài đặt, ở giao diện sáng</sub></td>
</tr>
</table>

Ảnh chụp với game *Trash Dash*, tức [Endless Runner Sample Game](https://github.com/Unity-Technologies/EndlessRunnerSampleGame) của Unity Technologies, được build cho Android bằng IL2CPP. Game và hình ảnh trong game thuộc về Unity Technologies.

## Làm được những gì

✅ dùng được · 🟡 dùng được một phần · ❌ chưa được

| Nội dung trong game | Xem trong app | Xuất | Ghi chú |
|---|:---:|:---:|---|
| Script game Mono | ✅ | ✅ | C# lấy từ assembly |
| Script game IL2CPP ARM64 | ✅ | ✅ | C# lấy từ mã máy. Chỗ không đọc được thành comment |
| Script game IL2CPP cho chip khác | 🟡 | 🟡 | Chỉ có khai báo |
| Script mà game tự nạp, ví dụ bằng HybridCLR | ✅ | ✅ | C# lấy từ assembly trong bundle hoặc `StreamingAssets`, kể cả khi bị mã hóa hay đổi cấu trúc. Lời gọi bị Obfuz giấu được trả về như cũ. Xem [bên dưới](#code-mà-game-tự-nạp) |
| Lua | ✅ | ✅ | Mã nguồn lấy từ file đã biên dịch của Lua 5.1 đến 5.4, kể cả khi bị bảo vệ kiểu đơn giản. Chưa hỗ trợ LuaJIT |
| Script compile được trong Unity | – | ✅ | Unity trên máy kiểm tra sau khi xuất, câu lệnh lỗi thành comment. Game bị làm rối tên thì còn nhiều lỗi |
| Package gốc | – | ✅ | Dùng bản gốc của URP, uGUI, Addressables, UniTask và khoảng 170 package khác từ Unity và OpenUPM thay cho code được rã. Phiên bản có thể lệch một chút |
| Texture, sprite | ✅ | ✅ | PNG, TGA, BMP hoặc JPEG |
| Âm thanh | ✅ | ✅ | Định dạng gốc hoặc WAV |
| Video | 🟡 | ✅ | Chỉ phát được trên Windows |
| Mesh | ✅ | ✅ | Dạng của Unity, thêm được OBJ |
| Prefab, scene | ✅ | ✅ | Xem 3D, cây đối tượng, dạng chữ |
| Giao diện dạng Canvas (uGUI, TextMesh Pro) | ✅ | ✅ | Ảnh, chữ, bố cục, mặt nạ. Không có phần do script tạo lúc chạy |
| UI Toolkit, hiệu ứng hạt | ❌ | ✅ | Chưa xem trước được, chỉ có dạng chữ |
| Shader Vulkan, OpenGL, Direct3D 11, Metal | ✅ | ✅ | HLSL kèm biến thể theo từ khóa. Metal mới thử với file do Unity build cho iOS, chưa thử với game thật |
| Shader do công cụ của Apple biên dịch sẵn | ❌ | 🟡 | Chỉ có khung và thuộc tính |
| Animation clip, animator controller | 🟡 | ✅ | Xem dạng chữ. Unity 6 nạp được và khớp với file gốc của game mẫu |
| Material, font, văn bản, asset khác | ✅ | ✅ | |

| Game và máy | |
|---|---|
| Mở được mà không cần giải nén | Thư mục game, APK, XAPK, OBB, IPA, asset bundle, file `.assets` |
| Asset bundle bị mã hóa | 🟡 XOR, cộng trừ, AES và mã hóa của bản Unity Trung Quốc, nếu tìm được khóa hoặc bạn nhập khóa. Xem [bên dưới](#asset-bundle-bị-mã-hóa) |
| Bundle trên server của game | ✅ Liệt kê và tải bundle của Addressables, YooAsset và AssetBundle của Unity, rồi mở cùng game. Nếu game chỉ nhận địa chỉ lúc chạy thì bạn phải nhập. Xem [bên dưới](#bundle-trên-server) |
| Máy Android và máy ảo | ✅ Kéo APK của game đã cài qua `adb` rồi mở |
| Windows x64, macOS Apple Silicon | ✅ Đã thử với game, kết quả giống nhau |
| Windows ARM64 | 🟡 Build được, chưa thử trên máy thật |
| Linux x64 | 🟡 Đã thử với một game trên Ubuntu 22.04 trong WSL, kết quả giống nhau. Chưa thử trên máy chỉ cài Linux |
| Ngôn ngữ, bản mới | Tiếng Anh và tiếng Việt. App tìm bản mới khi đang mở, tắt được |

### Số liệu

Cột đầu ai cũng kiểm tra lại được vì mã nguồn của game này công khai. Hai cột sau là game đã phát hành.

| | Trash Dash, IL2CPP | Game 1, IL2CPP | Game 2, Mono |
|---|---:|---:|---:|
| Method có code | 69.226 | 130.939 | 220.229 |
| Đọc được, không còn chỗ thiếu | 62.809 (90,7%) | 117.776 (89,9%) | 220.224 (99,99%) |
| Riêng code của chính game | 591/600 (98,5%) | 7.371/7.444 (99,0%) | tất cả |
| Lỗi compile của mọi script trước khi sửa, khi rã cả package | 156 | 155 | 105 |
| Như trên, khi dùng package gốc | 0 | | |
| Câu lệnh và method thành comment | 106 và 8 | 120 và 30 | 61 và 43 |
| … trong đó thuộc code của chính game | 0 | 1 | 1 |
| **Lỗi compile trong Unity 6 sau khi sửa** | **0** | **0** | **0** |
| Pass shader chuyển được thành HLSL | 244/246 | | |

"Không còn chỗ thiếu" không có nghĩa là đúng hoàn toàn. Các số liệu khác và lỗi đã biết nằm trong [docs/status.md](docs/status.md).

## Cài đặt

Tải file hợp với máy ở trang [releases](https://github.com/hoz17/RustRipper/releases), giải nén rồi mở `RustRipper`. Trên Windows và macOS không cần cài thêm gì.

| File | Máy |
|---|---|
| `RustRipper-<phiên bản>.zip` | Windows 10 hoặc 11, x64. Đa số máy dùng bản này |
| `RustRipper-<phiên bản>-windows-arm64.zip` | Windows 11 trên chip ARM. Bản này chưa được thử trên máy thật |
| `RustRipper-<phiên bản>-macos-arm64.zip` | macOS trên Apple Silicon |
| `RustRipper-<phiên bản>-linux-x64.tar.gz` | Linux x64 có glibc 2.35 trở lên, ví dụ Ubuntu 22.04. App cần X11 hoặc Wayland, OpenGL và ALSA (`libasound2`) |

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

### Lấy game từ máy Android

Bấm **Lấy game từ máy Android…** ở màn hình đầu, hoặc **Android…** ở thanh trên. App liệt kê các máy mà `adb` thấy và các game Unity đã cài trên đó. Chọn game rồi bấm **Kéo APK và mở**.

- Máy thật cần bật gỡ lỗi USB. Với máy ảo hoặc máy trong mạng, nhập địa chỉ rồi bấm **Kết nối**. Nếu để trống, app dùng `127.0.0.1:5555`.
- App nói chuyện với server `adb` đang chạy. Nếu chưa có, app tự khởi động `adb` tìm thấy trong `PATH`, Android SDK hoặc Unity Editor.
- App chỉ chép file APK, không chép dữ liệu của game hay file OBB, và không thay đổi gì trên máy.
- File được lưu trong `Downloads\RustRipper\<tên package>-<phiên bản>`. Có thể đổi thư mục này trong cửa sổ.

### Bundle trên server

Nhiều game chỉ có một phần asset trong APK, phần còn lại tải từ server lúc chạy. Khi mở game như vậy, app hiện cửa sổ **Bundle trên server** với các bundle còn thiếu. Chọn bundle rồi bấm **Tải và mở**: app tải về và tự mở lại game cùng các bundle đó. Nút **Server…** ở thanh trên mở lại cửa sổ này.

| Game dùng | Danh sách lấy từ | Địa chỉ server |
|---|---|---|
| Addressables | Catalog `.bin` hoặc `.json` trong game | Thường có sẵn trong catalog |
| YooAsset | File `.bytes` của package | Bạn nhập, vì danh sách không ghi |
| AssetBundle của Unity | `AssetBundleManifest` | Bạn nhập, vì danh sách không ghi |

- **Tìm danh sách mới hơn** hỏi server xem có danh sách mới hơn bản trong game không. Nếu game chỉ tính một phần của địa chỉ khi chạy, chẳng hạn tên kênh, hãy nhập phần đó trước.
- Nếu một phần địa chỉ chỉ được tính khi game chạy, cửa sổ hiện ô để nhập. Menu **Có trong code** gợi ý các địa chỉ tìm thấy trong code của game.
- **Danh sách khác** nhận địa chỉ của catalog, danh sách YooAsset, hoặc thư mục asset bundle. Dùng khi game không có sẵn danh sách.
- App không dò tìm file trên server, mà chỉ tải các file có trong danh sách. Địa chỉ mà game nhận từ API lúc chạy thì app không tự tìm được.
- Nếu một bundle có cả trong APK và trong thư mục tải về, app dùng bản tải về.

### Asset bundle bị mã hóa

Nhiều game mã hóa hoặc giấu asset bundle, ví dụ game dùng YooAsset. App tự nhận ra các kiểu sau:

| Kiểu | Khóa lấy từ đâu |
|---|---|
| Có dữ liệu khác nằm trước bundle, hoặc chữ ký bị thay | Không cần khóa |
| XOR hoặc cộng với khóa lặp lại không quá khoảng 35 byte, hoặc với bộ đếm | Tính ra từ phần đầu của bundle |
| XOR, cộng hoặc trừ với khóa dài hơn | Tên bundle, tên file, chuỗi trong code của game, hoặc khóa bạn nhập |
| AES-ECB, AES-CBC, AES-CTR | Chuỗi trong code của game hoặc khóa bạn nhập. Không cần biết IV |
| Mã hóa của bản Unity Trung Quốc | Như trên |

Game có thể chỉ mã hóa phần đầu của file, và có thể chèn thêm byte trước đó. Chuỗi được thử ở dạng chữ, số hex, Base64, MD5 và SHA-256.

Thanh trạng thái cho biết đã giải mã bao nhiêu file, và bao nhiêu file không đọc được. Đưa chuột vào để xem kiểu mã hóa hoặc lý do. Nếu bạn biết khóa, nhập vào **Cài đặt › Mở game** hoặc dùng `--key`.

App không mở được kiểu mã hóa khác, khóa được tính lúc chạy (ví dụ từ mật khẩu và salt) hay tải từ server, và file bị mã hóa mà không phải bundle, như `global-metadata.dat`.

### Code mà game tự nạp

Nhiều game để phần lớn code trong file riêng để cập nhật mà không cần qua cửa hàng. App tự tìm và đọc các file này:

- **Assembly .NET**, ví dụ `Assembly-CSharp.dll.bytes` của HybridCLR, trong bundle hoặc trong `StreamingAssets`. File bị mã hóa được mở bằng các kiểu và khóa như với bundle. Nếu file bị đổi cấu trúc để công cụ khác không đọc được, app tự tìm ra thứ tự đúng. Code của các assembly này nằm trong project như script khác, và prefab dùng được chúng.
- **Lời gọi bị Obfuz giấu** sau method trung gian được thay bằng lời gọi thật. Tên đã bị đổi thì không lấy lại được.
- **File Lua đã biên dịch** thành mã nguồn, giữ nguyên tên và vị trí. Nếu file không còn tên biến, app tự đặt tên. Chọn dạng khác trong **Cài đặt** hoặc bằng `--lua`: `bytecode` là file đã biên dịch và gỡ bảo vệ, `original` là đúng dữ liệu của game.

Hàm Lua không đọc được sẽ thành comment kèm lý do, và app liệt kê các file như vậy sau khi xuất. App không đọc được LuaJIT.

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

### Tìm trong mọi file

Bấm biểu tượng kính lúp ở mép trái, hoặc Ctrl+Shift+F. Ô tìm kiếm tìm trong tên của mọi file và trong nội dung các file dạng văn bản: script, shader, prefab, scene và asset khác. Bấm biểu tượng hai tờ giấy phía trên, hoặc Ctrl+Shift+E, để quay lại cây thư mục.

| Nút trong ô | Phím | Ý nghĩa |
|---|---|---|
| Aa | Alt+C | Phân biệt chữ hoa, chữ thường |
| ab | Alt+W | Khớp cả từ |
| .* | Alt+R | Dùng biểu thức chính quy theo [cú pháp của Rust](https://docs.rs/regex/latest/regex/#syntax), áp dụng cho từng dòng |

Bấm vào một dòng kết quả để mở file ngay tại dòng đó. Sau khi bấm, có thể dùng phím mũi tên để đi qua các kết quả. Lần tìm đầu tiên lâu hơn vì app phải tạo code của mọi script, các lần sau dùng lại nội dung đó. App hiện tối đa 20 000 chỗ.

### Phím tắt

| Phím | Tác dụng |
|---|---|
| Ctrl+O | Mở file |
| Ctrl+Shift+O | Mở thư mục |
| Ctrl+E | Xuất toàn bộ project |
| Ctrl+P | Tìm file |
| Ctrl+Shift+F | Tìm trong mọi file |
| Ctrl+Shift+E | Hiện cây thư mục |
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
| Mở game | Mức độ tạo script, thư mục cho asset của bundle, phiên bản Unity cho file không ghi phiên bản, khóa cho file mã hóa, có hiện bundle trên server hay không |
| Xuất file | Định dạng texture, âm thanh và file Lua, file `.meta`, xuất thêm sprite dạng PNG và mesh dạng OBJ, thư mục, các loại file được chọn sẵn |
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

Tắt **Kiểm tra khi mở app** thì app không kết nối mạng, trừ khi bạn bấm **Kiểm tra ngay**, hoặc tải hay tìm danh sách trong cửa sổ **Bundle trên server**. App chỉ gửi tên RustRipper, không gửi thông tin về máy. Server của game sẽ thấy địa chỉ IP của bạn và các file bạn tải.

File cài đặt là `%APPDATA%\RustRipper\settings.json`. Dòng lệnh không dùng file này mà có các tùy chọn riêng.

## Xuất ra thư mục

Nút **Xuất…** ghi toàn bộ project. Muốn xuất một phần, bấm chuột phải vào file hoặc thư mục trong cây. Trong cửa sổ xuất bạn cũng bỏ chọn được từng loại file.

Thư mục xuất ra có cấu trúc của project Unity: `Assets`, `Packages`, `ProjectSettings`. File trùng tên sẽ bị ghi đè, file khác được giữ nguyên.

| Asset | Định dạng |
|---|---|
| Texture | PNG, hoặc TGA, BMP, JPEG nếu chọn trong cài đặt |
| Sprite | `.asset`, trỏ tới texture |
| Âm thanh | OGG, WAV hoặc MP3, tùy cách game lưu, hoặc luôn là WAV nếu chọn trong cài đặt. Âm thanh nhiều hơn hai kênh luôn là WAV |
| Video, font, văn bản | Dữ liệu gốc |
| File Lua đã biên dịch | Mã nguồn, hoặc file đã biên dịch nếu chọn trong cài đặt |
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
- Member mà Unity đã cắt bỏ nhưng interface vẫn cần thì được thêm lại, kèm ghi chú `not found in the game`. Gọi vào sẽ báo exception.
- Chưa sửa được các lỗi khác ở phần khai báo, ví dụ khi game bị làm rối tên khiến một field và một method trùng tên. Cửa sổ xuất liệt kê các lỗi còn lại.
- Nếu máy không có Unity, hoặc bạn tắt trong cài đặt (`--check no`), script được ghi nguyên như khi đọc được.

Dùng bằng dòng lệnh:

```
rustripper-cli list <game>
rustripper-cli show <game> --file <đường dẫn trong project>
rustripper-cli export <game> --output <thư mục> [--only <chữ có trong đường dẫn>]
rustripper-cli remote <game> [--newest yes] [--server <địa chỉ>] [--output <thư mục>]
rustripper-cli devices [--device <địa chỉ>]
rustripper-cli pull <package> [--device <tên>] --output <thư mục>
```

`remote` liệt kê các bundle trên server, và tải về nếu có `--output`. Sau đó mở game cùng thư mục đó: `rustripper-cli export <game> <thư mục> --output …`. Khi địa chỉ có phần trong ngoặc nhọn, dùng `--server` cho `{server}` và `--set <tên>=<giá trị>` cho phần khác. `--list <địa chỉ>` đọc một danh sách khác.

| Tùy chọn | Giá trị, giá trị đầu là mặc định |
|---|---|
| `--scripts` | `full`, `declarations`, `none` |
| `--folders` | `original`, `types` |
| `--unity` | Phiên bản cho file không ghi phiên bản, ví dụ `2022.3.0f1` |
| `--key` | Khóa cho asset bundle và assembly bị mã hóa, dạng chữ, số hex hoặc Base64 |
| `--lua` | `source`, `bytecode`, `original` |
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

## Tài liệu kỹ thuật (tiếng Anh)

| File | Nội dung |
|---|---|
| [docs/architecture.md](docs/architecture.md) | Các crate, đường đi của dữ liệu và lý do thiết kế như vậy |
| [docs/decompiler.md](docs/decompiler.md) | Cách biến code .NET và ARM64 thành C# |
| [docs/development.md](docs/development.md) | Build, test, công cụ tìm lỗi, cách phát hành |
| [docs/status.md](docs/status.md) | Tình trạng, số liệu, lỗi đã biết, việc tiếp theo |

## Giấy phép

GPL v3, xem [LICENSE.md](LICENSE.md). RustRipper được chuyển từ [AssetRipper](https://github.com/AssetRipper/AssetRipper) sang Rust và không liên kết với dự án đó. Ghi công các dự án khác nằm trong [THIRD_PARTY.md](THIRD_PARTY.md).

RustRipper không được Unity Technologies hay các công ty liên kết của họ tài trợ, và không liên kết với họ. "Unity" là nhãn hiệu đã đăng ký của Unity Technologies hoặc các công ty liên kết tại Hoa Kỳ và các nơi khác.

Chỉ dùng RustRipper với những game mà bạn được phép đọc file.
