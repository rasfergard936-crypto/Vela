# 03 — Mimari, "İki Kez Tasarla" Analizi ve ADR Kayıtları

Bu belge, kritik her mimari karar için en az iki alternatifin kıyaslanmasını ve kilitlenen kararların (**ADR**) bağlam/bedel özetlerini içerir.

---

## 1. Crate Mimarisi ve Tek Yönlü Bağımlılık Haritası (DAG)

```text
                    ┌──────────────────────┐
                    │      vela-app        │  İnce Tauri v2 kabuğu + Command/Event köprüsü + Loglama
                    └──────────┬───────────┘
                               │
                               ▼
                    ┌──────────────────────┐
                    │     vela-engine      │  Başsız Görev Orkestrasyonu + HTTP/2 HLS/DASH + RPS
                    └────┬───────────┬─────┘
                         │           │
                         ▼           ▼
                ┌─────────────┐ ┌─────────────┐
                │ vela-tools  │ │ vela-store  │
                │ yt-dlp/mux  │ │ SQLite WAL  │
                └──────┬──────┘ └──────┬──────┘
                       │               │
                       └───────┬───────┘
                               ▼
                    ┌──────────────────────┐
                    │      vela-core       │  Saf Domain, State Machine,
                    │  (Sıfır I/O, Safe)   │  M3U8/MPD AST & Güvenlik
                    └──────────────────────┘
```
*(Faz 4'te aynı katman kuralıyla yanına ince `vela-bridge` Chrome Native Messaging ikilisi eklenecektir.)*

### Kesin Yasaklı Bağımlılıklar
- `vela-core` → **hiçbir** iç crate'e, `tokio`'ya, `reqwest`'e, `std::fs`'ye, `rusqlite`'a veya Tauri'ye bağımlı olamaz (`#![forbid(unsafe_code)]`).
- `vela-store` ve `vela-tools` → birbirini ve `vela-engine`'i import edemez.
- `vela-engine` → başsız orkestrasyon için `vela-core`, `vela-store` ve `vela-tools`'u kullanır; `tauri`'yi veya `vela-app`'i **asla** bilemez, arayüze ilerlemeyi yalnızca `tokio::sync::mpsc` / `watch` olay kanalıyla bildirir.
- `vela-app` → yalnızca ince Tauri komut + olay köprüsü ve uygulama kabuğudur (indirme/mux/verify orkestrasyonu içermez).
- `ui/` (Svelte) → dosya sistemine veya harici süreçlere doğrudan dokunamaz; yalnızca Tauri Command + Event köprüsüyle `vela-app`'le konuşur.

---

## 2. Mimari Karar Kayıtları (ADR)

### ADR-001: Masaüstü Kabuğu ve Arayüz — Tauri v2 + Svelte 5 + TypeScript
- **Bağlam:** Windows'ta hafif, düşük bellekli, hızlı açılan, native tepsi/bildirim destekli ve tek tasarım sistemini koruyan arayüz gerekli.
- **Kıyaslanan Alternatifler:**
  1. *Python + pywebview (WinForms/CLR):* Mevcut sistemde 330 satır ham Win32 `ctypes` yaması, yavaş PyInstaller açılışı ve yüksek bellek maliyeti yarattı.
  2. *Electron:* ~150+ MB paket boyutu ve gereksiz ikinci Chromium süreci.
  3. *Tauri v2 (Rust) + Svelte 5 + TypeScript:* Windows'taki yerleşik WebView2'yi kullanır (~8–12 MB binary, 0.2 sn açılış, ~35 MB RAM), Svelte 5 derlenmiş çıktı verir (sanal DOM yükü yok), Rust çekirdeğiyle sıfır HTTP portu olmadan doğrudan IPC yapar.
- **Karar:** **Tauri v2 + Svelte 5 + TypeScript** seçildi.
- **Bedel:** Makinede Rust toolchain + MSVC C++ Build Tools kurulumu gerekir (Pre-Flight adımında çözülür).

### ADR-002: Çekirdek İndirme Motoru — Hibrit (Resmi `yt-dlp.exe` Çözümleyici + Rust HTTP/2 Motoru + `ffmpeg.exe` Muxer)
- **Bağlam:** Eski sistemin en büyük acısı, `yt-dlp`'nin Python HTTP/1.1 parça indiricisiyle küçük ses segmentlerinde 429 yemesi, kilitlenmesi ve yavaşlamasıydı. Ancak binlerce site için sıfırdan extractor yazmak imkansızdır.
- **Kıyaslanan Alternatifler:**
  1. *Tamamen `yt-dlp.exe` sarmalayıcısı:* Site desteği tam ve `--progress-template "%(progress)j"` temiz, fakat HLS/DASH'ı yine Python HTTP/1.1 `FragmentFD` ile indirir → **aynı ses yavaşlaması ve head-of-line blocking devam eder.**
  2. *`yt-dlp.exe` + `N_m3u8DL-RE`:* `N_m3u8DL-RE` HLS/DASH'ta çok hızlıdır ama yalnızca ANSI terminal çıktısı üretir (yapısal JSON ilerleme akışı zayıftır), video+ses arası paylaşımlı adaptif RPS regülatörü vermez, ayrıca +40 MB .NET AOT ikilisi ve ayrı bir alt süreç yönetimi getirir.
  3. *`yt-dlp.exe` + `aria2c`:* `aria2c` tek büyük dosyada çok iyidir ama HLS/DASH manifest ayrıştırması, AES-128 çözmesi ve akış bilinci yoktur.
  4. *Hibrit Çekirdek (`yt-dlp.exe` Extractor/Fallback + Saf Rust HTTP/2 HLS/DASH/Range Motoru + `ffmpeg.exe` Muxer):*
     - `yt-dlp.exe --dump-single-json`: Tüm sitelerden (YouTube, X, Instagram vb.) meta veri ve ham akış URL/manifestlerini çıkarır; yalnızca Rust motorunun desteklemediği egzotik protokollerde (RTMP vb.) indirme yedeği olarak çalışır.
     - Rust (`reqwest` HTTP/2 + `m3u8-rs` + `dash-mpd` + `aes`): Segmentleri HTTP/2 multiplexing ile indirir, SQLite checkpoint tutar, RPS sınırını kendisi yönetir.
     - `ffmpeg.exe`: Tek geçişte video + ses (+ altyazı) birleştirir.
- **Karar:** **Alternatif 4 (Hibrit Çekirdek)** seçildi.
- **Bedel:** Rust içinde HLS (AES-128 dahil) ve temel DASH MPD segment indiricisini yazmak gerekir; bunun karşılığında hız, kararlılık, pause/resume ve gözlemlenebilirlik %100 kontrolümüz altına girer. Bu risk **Faz 0 (Spike)** ile ilk günden test edilip kanıtlanacaktır.

### ADR-003: Hız Kontrolü — Çift Eksenli Eşzamanlılık + Token-Bucket RPS Regülatörü
- **Bağlam:** Eski tek sayaçlı/aralıklı AIMD hem video→ses geçişinde ortalama boyut zehirlenmesi yaşıyor, hem sayaç sıfırlama hatası yüzünden kilitleniyor, hem de VBR sahnelerde yanlış pozitif ceza veriyordu.
- **Kıyaslanan Alternatifler:**
  1. *Eski sabit bekleme aralığı + tek AIMD sayacı:* Küçük ses segmentlerini boğar, thread'leri tek kuyruğa kilitler.
  2. *Bağımsız `(host, StreamKind)` Eşzamanlılık Semaforu + Token-Bucket RPS Pacing:*
     - Her görevde Video ve Ses ayrı akışlardır (`StreamKind::Video`, `StreamKind::Audio`).
     - **Büyük segment akışı (Video):** Başlangıç `4`, üst sınır `6` eşzamanlı istek (HTTP/2 üstünde 4–6 stream zaten hattı doyurur; 12 sadece WAF tetikler).
     - **Küçük segment akışı (Ses):** Başlangıç `2`, üst sınır `3` eşzamanlı istek + yumuşak **Token-Bucket RPS limiti** (başlangıç `8.0 req/s`).
     - **429 Tepkisi:** `Retry-After` başlığı varsa kesinlikle uyulur (üst sınır 30 sn); yoksa kısa jitter'lı geri çekilme (`2s, 5s, 10s`). Host'un RPS token hızı `× 0.70` düşürülür; 15 sn 429'suz akıştan sonra `+0.5 req/s` ile yumuşakça tırmanır.
     - **VBR Sahne Kuralı:** MB/s hızındaki düşüşlere bakarak **ASLA** hız cezası verilmez! Yalnızca gerçek ağ sinyalleri (`429`, `503`, timeout, TCP reset) hız sınırını etkiler.
     - **Opsiyonel Global Bant Genişliği Limiti:** Kullanıcı ayarından gelen MB/s sınırı ayrı bir bayt kovasıyla uygulanır.
- **Karar:** **Alternatif 2 (Çift Eksenli + Token-Bucket RPS)** seçildi.
- **Bedel:** Ayrı video ve ses kovalarının ayarlanması gerekir; Faz 0 simülasyonuyla parametreler doğrulanacaktır.

### ADR-004: Kalıcı Durum ve Segment Checkpoint — SQLite (WAL Modu)
- **Bağlam:** Düz `gecmis.json` dosyası hem her güncellemede baştan yazılıyordu hem de segment bazlı kaldığı yerden devam etmeyi desteklemiyordu.
- **Karar:** `%LOCALAPPDATA%\Vela\vela.db` konumunda **SQLite (`rusqlite`, bundled, WAL + `PRAGMA foreign_keys = ON`)** kullanılır.
- **Bedel:** Küçük şema migration disiplini gerektirir (`schema_version` / sıralı SQL migration'lar).

### ADR-005: Dış Araç Yönetimi — Bağımsız Resmi İkililer + SHA-256 Doğrulama
- **Bağlam:** Eski sistemde `yt-dlp` Python içine gömülüydü ve sıcak güncelleme için kırılgan `zipimport` + `sys.meta_path` hilesi kullanılıyordu.
- **Karar:** `%LOCALAPPDATA%\Vela\bin\` altında resmi `yt-dlp.exe`, `ffmpeg.exe`, `ffprobe.exe` bağımsız ikili olarak tutulur. İlk açılışta katı HTTPS + SHA-256 ile kurulur. `yt-dlp` güncellemesi doğrudan `yt-dlp.exe -U` ile yapılır. Tüm alt süreçler **Windows Job Object (`KILL_ON_JOB_CLOSE`)** altında çalıştırılır.

### ADR-006: Tarayıcı Köprüsü (Faz 4) — Chrome Native Messaging
- **Bağlam:** Localhost `47891` HTTP sunucusu sabit port çakışması, kullanıcıya anahtar kopyalatma ve 400 satırlık CORS/CSRF savunması gerektiriyordu.
- **Karar:** Faz 4'te Chrome eklentisi **`chrome.runtime.connectNative`** ile doğrudan `vela-bridge.exe` üzerinden konuşur; sıfır açık TCP portu, sıfır eşleştirme anahtarı, masaüstü kapalıysa otomatik uyanma sağlanır.
