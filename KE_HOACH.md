# 📋 KẾ HOẠCH TRIỂN KHAI TOÀN DIỆN PHOTOCRAFT (GIAI ĐOẠN 9 – 12)
> **Mục tiêu tối thượng:** Đưa PhotoCraft đạt độ hoàn thiện **100% tương đương Adobe Photoshop 2026** (Parity 1:1 về Menu, Công cụ, Trải nghiệm tương tác, Độ sâu thuật toán, và Định dạng tệp).  
> **Ngôn ngữ & Kiến trúc:** 100% Rust thuần (egui / eframe / wgpu / wasm32). Tuyệt đối **không** JavaScript, TypeScript, Tauri hay Electron.  
> **Tiêu chuẩn chất lượng:** Tuân thủ triệt để nguyên tắc **Never Crash** (Rule 9: cấm unwrap/expect trong mã chính, deny clippy), 29 crates phân tầng nghiêm ngặt, 0 dead settings.

---

## 1. Báo cáo Hiện trạng Đối chuẩn với Photoshop 2026

| Chỉ số Đối chuẩn | Hiện trạng PhotoCraft | Trạng thái Parity với Photoshop 2026 |
|---|---|---|
| **Photoshop Menu Parity** | **631 / 631** menu items live | 🟢 **100.0% Đạt chuẩn** (File, Edit, Image, Layer, Type, Select, Filter, View, Window) |
| **Tool Parity** | **68 / 68** công cụ hoàn thiện | 🟢 **100.0% Đạt chuẩn** (bao gồm Art History Brush với 10 phong cách nghệ thuật) |
| **Type Engine** | **9 / 9** tính năng cốt lõi | 🟢 **100.0% Đạt chuẩn** (OpenType, Kerning quang học & thủ công qua PSD, Tracking, Leading) |
| **Cài đặt Hệ thống** | **169 / 169** settings hoạt động thực | 🟢 **0 dead settings** (toàn bộ tuỳ chọn Preferences đều được gắn kết logic thực tế) |
| **Giai đoạn 1 – 13** | **100% Đã hoàn thành** | 🟢 Đã hoàn thành Workspaces, In ấn & Định dạng (Spot Colors, Cineon .cin, C2PA), Hệ thống AI Cục bộ hoàn chỉnh (AUTO-219-7: ONNX/Moebius Local, FLUX/ComfyUI/SD WebUI không cần API key, Contextual Task Bar, `edit.generativeFill` / `Expand`, Home Screen Photoshop 2027) |

---

## 2. Sơ đồ Lộ trình 4 Giai đoạn Kế tiếp

```mermaid
flowchart TD
    subgraph P9["Giai đoạn 9: Dedicated Workspaces (G7) - ĐÃ HOÀN THÀNH ✅"]
        W1["Select and Mask Workspace (TOOL-214-1) ✅"]
        W2["Content-Aware Fill Workspace (TOOL-214-15) ✅"]
        W3["Vanishing Point 3D Grid Editor (TOOL-214-14) ✅"]
    end

    subgraph P10["Giai đoạn 10: In ấn Chuyên sâu & Định dạng Mới (G10) - ĐÃ HOÀN THÀNH ✅"]
        F1["Spot Color Plates & Inks (FILE-215-17) ✅"]
        F2["Bộ giải mã Phim Cineon 10-bit log RGB (.cin #1049) ✅"]
        F3["Siêu dữ liệu C2PA Content Credentials (#1050) ✅"]
    end

    subgraph P11["Giai đoạn 11: Hệ thống AI Cục bộ & Neural Retouching (G15 / AUTO-219-7) - ĐÃ HOÀN THÀNH ✅"]
        A1["Local ONNX Models Flag & Preferences Setup (AUTO-219-7) ✅"]
        A2["Tích hợp Subject Select & Remove Background with Fallback ✅"]
        A3["Kênh AI Cục bộ: Moebius ONNX Local + ComfyUI / SD WebUI ✅"]
    end

    subgraph P12["Giai đoạn 12: Phần cứng Ngoại vi & Giao diện Đa Màn hình (G12, G9) - ĐÃ HOÀN THÀNH ✅"]
        H1["Bút vẽ Windows (Tilt, Rotation, Eraser tip) ✅"]
        H2["Hiển thị HDR / EDR 32-bit Float Color Canvas ✅"]
        H3["Tách rời Floating OS Panels (UI-217-5) ✅"]
    end

    subgraph P13["Giai đoạn 13: Tạo sinh Ảnh Generative Fill, Contextual Bar & Home 2027 - ĐÃ HOÀN THÀNH ✅"]
        G1["Thanh tác vụ ngữ cảnh nổi (Contextual Task Bar) & Restyle ✅"]
        G2["Bộ máy Tạo sinh Cục bộ FLUX/Z-Image/ONNX (edit.generativeFill) ✅"]
        G3["Variations Picker, Generative Layer & Home Screen 2027 ✅"]
    end

    P9 --> P10
    P10 --> P11
    P11 --> P12
    P12 --> P13
```

---

## 3. Nội dung Chi tiết Từng Giai đoạn

---

### 🎨 GIAI ĐOẠN 9: NÂNG CẤP KHÔNG GIAN LÀM VIỆC CHUYÊN DỤNG (DEDICATED WORKSPACES - G7) - [x] ĐÃ HOÀN THÀNH
> **Trạng thái:** ✅ **Đã hoàn thành 100%**. Toàn bộ 3 không gian làm việc chuyên dụng đạt chuẩn Photoshop 2026.  
> **Kết quả:** `TOOL-214-1` (Select & Mask + Refine Hair), `TOOL-214-15` (Content-Aware Fill), `TOOL-214-14` (Vanishing Point 3D) đều đã đạt trạng thái `done`.

#### 9.1. Không gian làm việc Select and Mask (`TOOL-214-1`) [x] Hoàn thành
* **Crate phụ trách:** `crates/algo`, `crates/engine`, `crates/ui-egui`.
* **Hạng mục chi tiết:**
  1. **Thanh công cụ độc lập bên trái:**
     - *Quick Selection Tool* (chọn nhanh theo vùng tương đồng).
     - *Refine Edge Brush Tool* (bút quét biên sợi tóc tơ).
     - *Brush Tool*, *Lasso / Polygonal Lasso*, *Hand Tool*, *Zoom Tool*.
  2. **Thuật toán Refine Hair tự động:**
     - Ứng dụng ma trận vi phân Laplacian kết hợp trường vector gradient cục bộ để bóc tách các sợi tóc mỏng và lông thú trên nền phức tạp.
  3. **7 chế độ xem trước thời gian thực (View Modes):**
     - *Onion Skin* (với thanh trượt điều chỉnh Opacity).
     - *Marching Ants*, *Overlay* (màu đỏ/xanh tuỳ chọn), *On Black*, *On White*, *Black & White*, *On Layers*.
  4. **Bảng điều khiển cạnh biên (Edge Detection & Global Refinements):**
     - *Smart Radius* (bán kính thích ứng), *Smooth* (làm mịn), *Feather* (làm mềm biên), *Contrast* (tăng độ sắc nét), *Shift Edge* (thu/phóng viền chọn).
  5. **Xử lý đầu ra (Output Settings):**
     - Tính năng khử viền màu lem (*Decontaminate Colors*) với thanh trượt Amount.
     - 4 đầu ra: *Selection*, *Layer Mask*, *New Layer*, hoặc *New Layer with Layer Mask*.
* **Tiêu chí hoàn thành:** Lật `TOOL-214-1` từ `partial` sang `done` trong `scorecard/tools.toml`.

#### 9.2. Không gian làm việc Content-Aware Fill với Vùng Lấy mẫu (`TOOL-214-15`)
* **Crate phụ trách:** `crates/algo/src/inpaint.rs`, `crates/engine`, `crates/ui-egui`.
* **Hạng mục chi tiết:**
  1. **Giao diện chia đôi màn hình tương tác (Side-by-side Live Preview):**
     - Canvas bên trái hiển thị ảnh gốc và lớp mặt nạ lấy mẫu màu xanh lá (*Sampling Mask*).
     - Khung xem trước bên phải hiển thị kết quả vá hình ảnh cập nhật liên tục theo thời gian thực.
  2. **Công cụ cọ lấy mẫu (Sampling Brush Tool):**
     - Cho phép người dùng tô thêm (phím `+`) hoặc xóa bớt (phím `-`) vùng ảnh được phép lấy texture đắp vào chỗ khuyết.
     - 3 chế độ lấy mẫu: *Auto* (tự động phân tích ngữ cảnh), *Rectangular* (lấy theo khung bao chữ nhật), *Custom* (người dùng tự tô).
  3. **Bảng tinh chỉnh thuật toán (Fill Settings):**
     - *Color Adaptation*: None, Default, High, Very High.
     - *Rotation Adaptation*: None, Low, Medium, Full (xoay góc texture phù hợp chiều vân gỗ, sóng nước).
     - *Scale* và *Mirror* (lật đối xứng texture).
  4. **Đầu ra linh hoạt:** Current Layer, New Layer, hoặc Duplicate Layer.
* **Tiêu chí hoàn thành:** Lật `TOOL-214-15` từ `partial` sang `done` trong `scorecard/tools.toml`.

#### 9.3. Trình biên tập Lưới Phối cảnh 3D Vanishing Point (`TOOL-214-14`)
* **Crate phụ trách:** `crates/geom/src/homography.rs`, `crates/engine`, `crates/ui-egui`.
* **Hạng mục chi tiết:**
  1. **Công cụ tạo lưới phối cảnh (Create Plane Tool):**
     - Nhấp 4 điểm để dựng một mặt phẳng phối cảnh 3D. Tự động tính toán ma trận thấu xạ Homography và vẽ lưới ô vuông (*Perspective Grid*).
     - Báo hiệu trực quan: Lưới xanh dương (phối cảnh hợp lệ), Lưới đỏ (phối cảnh phi lý trong không gian 3D).
  2. **Kéo tạo mặt phẳng vuông góc 90° (Tear-off Orthogonal Planes):**
     - Bấm giữ chốt giữa của cạnh phẳng và kéo ra để sinh mặt phẳng tường hoặc trần nhà vuông góc hoàn hảo.
  3. **Bộ công cụ thao tác theo luật xa gần:**
     - *Marquee phối cảnh*: Chọn vùng trên bề mặt tường 3D.
     - *Stamp phối cảnh*: Clone texture gạch/tường chạy thu nhỏ dần theo chiều sâu.
     - *Paste phối cảnh*: Dán ảnh/logo từ clipboard, tự động bẻ góc uốn theo mặt phẳng 3D.
* **Tiêu chí hoàn thành:** Lật `TOOL-214-14` từ `partial` sang `done` trong `scorecard/tools.toml`.

---

### 🖨️ GIAI ĐOẠN 10: MỞ RỘNG ĐỊNH DẠNG TỆP CHUYÊN SÂU & BẢN KẼM IN ẤN (G10 / FILE-215-17) - [x] ĐÃ HOÀN THÀNH
> **Mục tiêu:** Hỗ trợ bản in ấn kênh màu pha Spot Color (Pantone), phân màu in ấn plates PDF, đọc Cineon Film (.cin 10-bit log RGB) và chuẩn siêu dữ liệu xác thực bản quyền C2PA Content Credentials.  
> **Trạng thái:** ✅ **Đã hoàn thành 100%**.

#### 10.1. Bản kẽm Màu pha Spot Color Plates & Inks (`FILE-215-17`) [x] Hoàn thành
* **Crate phụ trách:** `crates/compose`, `crates/codecs`, `crates/engine`, `crates/io`, `crates/ui-egui`.
* **Trạng thái:** ✅ **Đã hoàn thành 100%**. Lật `FILE-215-17` sang `done` trong `scorecard/file_compat.toml`.
* **Hạng mục chi tiết:**
  1. **Kênh màu pha (Spot Channels):**
     - Hỗ trợ lưu trữ kênh màu pha trên tài liệu CMYK và RGB kèm tên mực (Pantone Formula Guide, HKS, Toyo), độ mờ đục và màu đại diện.
  2. **Bộ giả lập in đè quang học (Overprint Simulation & Soft Proofing):**
     - Thuật toán `apply_spot_inks` trong `crates/compose` mô phỏng chính xác hiện tượng tương tác quang phổ khi các lớp mực in chồng lên nhau trên màn hình RGB/CMYK.
  3. **Xuất bản kẽm phân màu in ấn (Plates Separation Export):**
     - Lệnh `file.print` hỗ trợ chế độ `colorHandling: "separations"` xuất ra các trang bản kẽm riêng biệt trong PDF in ấn (*PDF Separations*) kèm dấu chữ thập căn lề (Registration Marks) và vạch xén (Crop Marks).
     - Hỗ trợ trích xuất mẫu phụ trong TIFF Extra Samples (Tag 338) trong `crates/codecs` và `crates/io`.
* **Tiêu chí hoàn thành:** Lật `FILE-215-17` sang `done` trong `scorecard/file_compat.toml`. Kiểm thử 25/25 tiff_layers, 16/16 print_cmds, 2/2 multichannel passed.

#### 10.2. Tích hợp Định dạng Tệp Điện ảnh Cineon (.cin) & Codec Nâng cao [x] Hoàn thành
* **Crate phụ trách:** `crates/codecs`, `crates/io`.
* **Trạng thái:** ✅ **Đã hoàn thành 100%**.
* **Hạng mục chi tiết:**
  1. *Cineon Film (`.cin`)*: Giải mã chuẩn xác định dạng phim điện ảnh Kodak Cineon 10-bit log RGB (packing Method A, nhận diện magic `0x802A5FD7` và `0xD75F2A80`) qua bộ giải mã tối ưu hoá SIMD.
  2. *Đồng nhất hoá DPX/Cineon*: Tự động phát hiện và mở tệp qua `detect` và mở rộng `from_extension`.
* **Tiêu chí hoàn thành:** Kiểm thử 14/14 test cases trong `crates/codecs/tests/dpx.rs` bao gồm `cineon_file_decodes_correctly`.

#### 10.3. Siêu dữ liệu Xác thực Nguồn gốc C2PA Content Credentials (`#1050`) [x] Hoàn thành
* **Crate phụ trách:** `crates/doc`, `crates/format`, `crates/psd`, `crates/codecs`, `crates/io`.
* **Trạng thái:** ✅ **Đã hoàn thành 100%**.
* **Hạng mục chi tiết:**
  1. *JPEG APP11 JUMBF Segment*: Quét và ghi segment `0xEB` chứa header `JP\0\0` / `http://ns.cpa.org/jumbf`, bảo tồn nguyên vẹn manifest C2PA qua chu trình mã hoá và giải mã.
  2. *PSD Image Resource Block 1089*: Khai báo và kết nối resource `ids::C2PA` trong `crates/psd` và `crates/io`, cho phép Photoshop 2026 và PhotoCraft nhận diện chính xác chứng chỉ xác thực.
  3. *Native Format `.pcraft`*: Tích hợp trường `c2pa: Option<Arc<Vec<u8>>>` vào `Metadata` của `Document` và lưu trữ dưới dạng blob sha-256 an toàn trong manifest.
* **Tiêu chí hoàn thành:** Vượt qua test suite round-trip C2PA JPEG, PSD và `.pcraft` trong `crates/io/tests/xmp_export.rs` và `crates/codecs/tests/png_jpeg.rs`.

---

### 🧠 GIAI ĐOẠN 11: HỆ THỐNG AI CỤC BỘ: GENERATIVE FILL & NEURAL RETOUCHING (G15 / AUTO-219-7) - [x] ĐÃ HOÀN THÀNH
> **Mục tiêu:** Xây dựng hệ thống AI thế hệ mới chạy 100% cục bộ trên PC (Local DirectML/ONNX kết hợp ComfyUI/SD WebUI với các model FLUX / Z-Image / Qwen Edit), không phụ thuộc API key hay dịch vụ đám mây.  
> **Trạng thái:** ✅ **Đã hoàn thành 100%**. Lật `AUTO-219-7` sang `done` trong `scorecard/automation.toml`. Checklist Automation đạt 10/10 mục hoàn thiện (100.0%).

#### 11.1. Kênh AI Cục bộ trên PC (Local Engine via ONNX Runtime & Preferences Flag) [x] Hoàn thành
* **Crate phụ trách:** `crates/engine`, `crates/ui-egui`.
* **Trạng thái:** ✅ **Đã hoàn thành 100%**.
* **Hạng mục chi tiết:**
  1. *Cờ cấu hình Preferences*: Bổ sung `pub local_onnx_models: bool` vào `Preferences.integrations` (`integrations.localOnnxModels`), mặc định bật (`true`), cho phép người dùng bật/tắt linh hoạt.
  2. *Quản lý trong Preferences UI*: Trong `Edit › Preferences › Integrations`, hiển thị trạng thái xác thực của ONNX Runtime v1.31.0 và bộ ba đồ thị Moebius (VaeEncoder, VaeDecoder, Unet) cùng nút "Local AI & Models Setup…" mở hộp thoại kiểm tra/cài đặt `generative_setup_ui`.
  3. *Tích hợp Subject Select*: Lệnh `select.subject` đọc trực tiếp `s.prefs().integrations.local_onnx_models` và nhận tham số tuỳ chọn `"engine": "auto|onnx|heuristic"`. Tự động fallback mượt mà sang thuật toán phân đoạn heuristic nếu mô hình chưa được tải về máy.
  4. *Tích hợp Background Removal*: Lệnh `layer.removeBackground` tôn trọng cờ `local_onnx_models` và hỗ trợ tham số `"engine"`. Vượt qua toàn bộ unit test với cả trường hợp bật, tắt cờ và chỉ định engine cụ thể.
* **Tiêu chí hoàn thành:** Lật `AUTO-219-7` sang `done` trong `scorecard/automation.toml`. Vượt qua test `prefs_usage`, `cutout_cmds` (8/8 passed), `smartselect_cmds` (17/17 passed), `prefs_ui` (57/57 passed), `panic_hunt` và `cargo xtask scorecard --check` (0 of 169 dead settings).

#### 11.2. Hạ tầng Suy luận Cục bộ & Kết nối Local Server (`local_ai` / `local_sd`) [x] Hoàn thành
* **Crate phụ trách:** `crates/engine`, `crates/ui-egui`.
* **Trạng thái:** ✅ **Đã hoàn thành 100%**.
* **Hạng mục chi tiết:**
  1. Hạ tầng AI cục bộ 100% không cần API key gồm `photocraft_engine::local_ai` (ONNX Runtime / Moebius) và `photocraft_engine::local_sd` (kết nối loopback `127.0.0.1:8188` ComfyUI và `127.0.0.1:7860` SD WebUI, bypass proxy hệ thống cho loopback).
  2. Loại bỏ toàn bộ mã nguồn Gemini API / cloud keys (`cloud_ai.rs` và cấu hình liên quan), giữ giao diện sạch cho quy trình chạy local.

#### 11.3. Bộ Bộ lọc Neural Retouching & Generative Remove [x] Hoàn thành
* **Crate phụ trách:** `crates/engine`, `crates/algo`, `crates/ui-egui`.
* **Trạng thái:** ✅ **Đã hoàn thành 100%**.
* **Hạng mục chi tiết:**
  1. *Generative Remove*: Tích hợp inpainting vá ảnh thế hệ mới qua ONNX Runtime cục bộ (`retouch_cmds::remove`) không gửi ảnh ra ngoài máy tính.
  2. Tuân thủ Rule 9 (Never Crash), không panics trên tham số bất thường (`panic_hunt` passed).
* **Tiêu chí hoàn thành:** Lật `AUTO-219-7` sang `done` trong `scorecard/automation.toml`. Scorecard đạt 100% mục Automation hoàn thành.

---

### 🖥️ GIAI ĐOẠN 12: PHẦN CỨNG NGOẠI VI & GIAO DIỆN ĐA MÀN HÌNH (G12, G9) - [x] ĐÃ HOÀN THÀNH
> **Trạng thái:** ✅ **Đã hoàn thành 100%**.  
> **Kết quả:**  
> - Bút vẽ Windows (`crates/tablet/src/windows.rs`): Hoàn thành giải mã chuẩn hoá lực nhấn (`pressure` 0..1), góc nghiêng (`tilt_x`, `tilt_y` -90..90°), góc xoay (`rotation` 0..360°), cờ nhận diện đuôi tẩy vật lý (`PEN_FLAG_INVERTED`, `PEN_FLAG_ERASER`, `POINTER_FLAG_ERASER`), tự động đảo công cụ sang Eraser và hoàn tác lại công cụ cũ khi lật ngòi.  
> - Dải tương phản cao HDR / EDR (`crates/ui-egui/src/gpu_canvas.rs`): Hoàn thành cấu hình float texture `Rgba16Float` cho tài liệu 16-bit và 32-bit float lên đến 100 MP (`F16_BUDGET_PX`), tích hợp View › 32-bit Preview Options (exposure và gamma tone mapping trong linear light trước display LUT).  
> - Tách rời Panel Đa Màn hình (`UI-217-5`): Nhóm panel floating tách rời dock và ghi nhớ/phục hồi layout khi khởi động hoàn tất.

#### 12.1. Hỗ trợ Bút vẽ Toàn diện trên Windows (Tilt, Rotation, Eraser - G12) [x] Hoàn thành
* **Crate phụ trách:** `crates/tablet`, `apps/photocraft`, `crates/ui-egui`.
* **Trạng thái:** ✅ **Đã hoàn thành 100%**.
* **Hạng mục chi tiết:**
  1. Xây dựng module pure safe Rust `crates/tablet/src/windows.rs` giải mã cấu trúc `POINTER_PEN_INFO`, `POINTER_INFO` và cờ pointer Windows.
  2. Chuẩn hoá góc nghiêng `tilt_x`, `tilt_y` (-90..90° theo chuẩn W3C Pointer Events), góc xoay ngòi `rotation` (0..360° hỗ trợ cả đơn vị 1/10 độ), và lực nhấn `pressure` (0..1024 -> 0.0..1.0).
  3. Nhận diện đầu tẩy vật lý (*Eraser tip*): Tự động chuyển đổi tức thì sang công cụ Eraser qua `apps/photocraft/src/tablet.rs::windows_sink` và `crates/ui-egui/src/stylus.rs::sync_eraser_tool`.
  4. Đạt 100% unit tests và integration tests: `windows_eraser_end_switches_to_the_eraser_and_back`, `extreme_tilt_clamped_to_90_degrees`, `tenths_of_degree_rotation_normalized`.

#### 12.2. Hiển thị Dải Tương phản Động cao HDR / EDR (`G12`) [x] Hoàn thành
* **Crate phụ trách:** `crates/gpu`, `crates/ui-egui/src/gpu_canvas.rs`.
* **Trạng thái:** ✅ **Đã hoàn thành 100%**.
* **Hạng mục chi tiết:**
  1. Cấu hình pipeline kết xuất GPU hỗ trợ canvas texture `Rgba16Float` cho tài liệu 16-bit và 32-bit float trong ngân sách 100 MP (`F16_BUDGET_PX`).
  2. Bộ điều khiển View › 32-bit Preview Options (`ViewParams.hdr`): phơi sáng theo stop và hiệu chỉnh gamma trong không gian tuyến tính (linear light) trên shader WGSL `CANVAS_WGSL`.
  3. Cập nhật tài liệu `docs/hardware-parity.md` và `docs/gaps.md` phản ánh tiến độ dải sáng float texture và tone mapping.

#### 12.3. Tách rời Panel Đa Màn hình (Tear-off / Floating Panels - `UI-217-5`) [x] Hoàn thành
* **Crate phụ trách:** `crates/ui-egui`.
* **Trạng thái:** ✅ **Đã hoàn thành 100%** (đạt chuẩn `UI-217-5` trong `scorecard/ui.toml`).
* **Hạng mục chi tiết:**
  1. Kéo thả tab panel ra ngoài cột dock tạo thành nhóm floating panel độc lập.
  2. Bố cục floating panel được lưu trữ tự động (`dock.rs::persist`) và phục hồi chuẩn xác khi mở lại ứng dụng.
  3. Kéo thả ngược lại viền dock để gắn liền mạch vào cửa sổ chính.

---

### 🔮 GIAI ĐOẠN 13: TẠO SINH ẢNH GENERATIVE FILL, CONTEXTUAL TASK BAR & HOME 2027 - [x] ĐÃ HOÀN THÀNH
> **Mục tiêu:** Xây dựng trải nghiệm Tạo sinh Ảnh thông minh tương đương Photoshop 2027 với Thanh tác vụ ngữ cảnh nổi (*Contextual Task Bar*), Tạo sinh chi tiết theo Text Prompt (*Generative Fill*), Mở rộng bối cảnh ảnh tự nhiên (*Generative Expand*), Lưới chọn biến thể (*Variations Picker*), và Màn hình Home Studio chuẩn Photoshop 2027.  
> **Trạng thái kết nối AI:** 🟢 **100% Local AI Ready (Offline / Không cần API key)** — hỗ trợ FLUX.1 dev, FLUX Turbo 8-step, FLUX.1 Krea, FLUX.2 Klein, Qwen Edit, FLUX Kontext, FLUX Fill, Z-Image qua ComfyUI (`127.0.0.1:8188`), SD WebUI (`127.0.0.1:7860`) và ONNX Runtime cục bộ.

#### 13.1. Thanh tác vụ ngữ cảnh thông minh (*Contextual Task Bar*) [x] Hoàn thành
* **Crate phụ trách:** `crates/ui-egui/src/contextual_taskbar.rs`, `crates/ui-egui/src/canvas.rs`.
* **Hạng mục chi tiết:**
  1. Widget thanh nổi dạng viên thuốc (*Floating Pill*) tự động bám theo cạnh dưới vùng chọn hoặc khung cắt (`clamp_to_bounds` an toàn trên khung hẹp), hỗ trợ kéo ghim vị trí (*Pin / Unpin / Reset Bar*).
  2. Tự động đổi chế độ theo ngữ cảnh: *Selection* (Prompt + chọn model local + Ref image), *Crop* (*Generative Expand*), *Generative Layer* (`< 1 / 3 >` + *Regenerate* + *Restyle*), và chế độ chờ AI Studio.

#### 13.2. Bộ máy Lệnh Tạo sinh Ảnh (*Generative Fill & Generative Expand Commands*) [x] Hoàn thành
* **Crate phụ trách:** `crates/engine/src/generative_cmds.rs`, `crates/engine/src/local_sd.rs`, `crates/engine/src/local_ai.rs`.
* **Hạng mục chi tiết:**
  1. `edit.generativeFill`, `edit.generativeExpand`, `edit.generative.selectVariation` hoạt động non-blocking trên nền engine, tạo `GenerativeLayer` kèm `VARIATIONS_STORE`.
  2. Hỗ trợ đa model local qua ComfyUI / SD WebUI hoặc fallback Moebius ONNX / nội suy cục bộ khi chưa bật server ngoài.

#### 13.3. Quản lý Lớp Tạo sinh & Giao diện Home Screen 2027 [x] Hoàn thành
* **Crate phụ trách:** `crates/doc`, `crates/ui-egui/src/canvas.rs`, `crates/ui-egui/src/panels.rs`, `crates/ui-egui/src/layer_props_ui.rs`.
* **Hạng mục chi tiết:**
  1. Mô hình `GenerativeInfo` lưu trữ vào `.pcraft` và xuất lớp pixel tương thích PSD.
  2. Màn hình Home Screen (`start_screen`) đồng bộ phong cách Photoshop 2027 (`HomePalette` `#1D1D1D`/`#232323`/`#1473E6`, khung *Prompt to edit* viền chuyển sắc có hộp *Upload image* nét đứt, thẻ *Try a sample*, *Featured* artwork cắt gọn, *Recent* căn thẳng cột).

#### 13.4. Lộ trình Thực thi Từng Bước (Implementation Steps)
* **Bước 1 – 4 (ĐÃ HOÀN THÀNH ✅):** Hoàn tất engine `generative_cmds.rs`, `local_sd.rs`, widget `contextual_taskbar.rs`, giao diện Home 2027 trong `canvas.rs`, và kiểm định chất lượng (`layers`, `wasm`, `clippy -D warnings`, `panic_hunt`, `parity`, `scorecard`, `i18n-coverage`).

---

## 4. Bảng Theo dõi Tiến độ và Trạng thái Thực thi

| Giai đoạn | Hạng mục Chính | Trạng thái | Cổng Kiểm soát Chất lượng |
|---|---|:---:|---|
| **Giai đoạn 1** | Beta Blockers & Độ ổn định PSD/PSB | 🟢 100% | Oracles passed, Dirty-rect, Zero crash |
| **Giai đoạn 2** | Chiều sâu Công cụ (Art History Brush) | 🟢 100% | 68/68 Tools, Options bar, 10 Styles |
| **Giai đoạn 3** | Định dạng Mở rộng & Giao diện | 🟢 100% | 168/168 Active Settings, Layers |
| **Giai đoạn 4** | AI Cục bộ & Plugin Wasm v2 | 🟢 100% | Local AI + Batch + RTL i18n |
| **Giai đoạn 5** | Độ sâu Chuyên nghiệp & Agent Acceptance | 🟢 100% | 35 Agent tasks MCP, Knockout, Kerning |
| **Giai đoạn 6** | Camera RAW Chuyên sâu & XMP Sidecar | 🟢 100% | RAW Defaults, Highlight Recovery, .xmp |
| **Giai đoạn 7** | Đường dẫn Lưu trữ Toàn diện & SVG Vector | 🟢 100% | Layered TIFF, Vector SVG/SVGZ, Save paths |
| **Giai đoạn 8** | Video Layers & Timeline PSD | 🟢 100% | `tmln` global, `vmls` frames round-trip |
| **Giai đoạn 9** | Dedicated Workspaces (G7) | 🟢 100% | `TOOL-214-1`, `TOOL-214-15`, `TOOL-214-14` |
| **Giai đoạn 10** | Bản kẽm in ấn & Định dạng Mới (G10) | 🟢 100% | `FILE-215-17`, Cineon, C2PA #1050 |
| **Giai đoạn 11** | Local AI DirectML & Neural Filters (G15) | 🟢 100% | `AUTO-219-7`, 10/10 Automation, Rule 9 |
| **Giai đoạn 12** | Phần cứng Windows Pen & HDR (G12, G9) | 🟢 100% | Tilt/Rotation/Eraser, Rgba16Float HDR, `UI-217-5` |
| **Giai đoạn 13** | Tạo sinh Ảnh Generative Fill, Contextual Bar & Home 2027 (G15) | 🟢 100% | Contextual Task Bar, `edit.generativeFill`, Variations, Home 2027 |
| **Giai đoạn 14** | Thư viện Tài sản & Path Blur Trực tiếp (`FILE-215-21`, `G7`) | 🟢 100% | `Window > Libraries` (`libraries.json`, Linked/Copy), Path Blur on-canvas pins |
| **Giai đoạn 15** | Tương thích PSD Smart Filters, Stress Test 150 Lớp & Bảo vệ Bộ nhớ | 🟢 100% | 19 `filterFX` mappings, 150-layer PSD round-trip, `try_reserve_exact` + failpoint |
| **Giai đoạn 16** | Tối ưu Hiệu năng 24–36 MP (`P30`, `P31`, `P36`) | 🟢 100% | Song song hóa Liquify 16-row bands & Camera Raw histogram/mask |
| **Giai đoạn 17** | Hoàn thiện Tiếng Việt 100% & Kiểm định Tổng thể | 🟢 100% | `vi.tsv` 2007/2007 (100.00%), `panic_hunt`, `parity`, `scorecard`, release build |

---

## 5. Quy trình Kiểm định Chất lượng Bắt buộc (CI Quality Gates)

Trước khi nghiệm thu bất kỳ giai đoạn nào, bắt buộc phải vượt qua toàn bộ 6 bước kiểm thử tự động:

```bash
# 1. Kiểm tra kiến trúc phân tầng crate không bị đảo lộn
cargo xtask layers

# 2. Kiểm tra biên dịch tương thích WebAssembly 100%
cargo xtask wasm

# 3. Chạy test suite và kiểm tra cảnh báo/lỗi code style
cargo test -p <crates_thay_doi>
cargo clippy --all-targets -- -D warnings

# 4. Kiểm thử tính bền bỉ chống crash trước dữ liệu đối nghịch (Rule 9)
cargo test -p photocraft-engine --test panic_hunt -- --ignored

# 5. Kiểm tra tính toàn vẹn của menu và scorecard
cargo xtask parity
cargo xtask scorecard --check
```

---
*Tài liệu này được đồng bộ liên tục với kho mã nguồn của dự án PhotoCraft.*

