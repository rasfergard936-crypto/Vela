# Vela

**Vela**, DRM'siz video ve ses akışlarını hız düşmeden, ses takılmadan ve yarım kalmadan indiren **Rust + Tauri v2 + Svelte 5** tabanlı native Windows masaüstü medya indiricisidir.

> **Sürüm:** `v1.3.0` · **Mimari:** Portsuz Masaüstü + Chrome MV3 Native Messaging Köprüsü

---

## Öne Çıkan Özellikler

- **Yüksek Hızlı Rust HTTP/2 Aktarım Çekirdeği:** HLS (`.m3u8`, AES-128 dahil), DASH (`.mpd`) ve paralel çok parçalı HTTP Range (`HTTP 206`) akışlarını tek bağlantı havuzunda yönetir.
- **Çift Eksenli Eşzamanlılık + Token-Bucket RPS Regülatörü:** Video ve ses akışları birbirini kilitlemeden bağımsız hız sınırlarıyla paralel indirilir.
- **SQLite WAL Checkpoint & Çökme Kurtarma:** Gerçek Duraklat / Devam Et ve kapanma sonrası devam etmede tamamlanmış parçaların `%0`'ı tekrar indirilir.
- **Format ve Hız Profilleri:** `MP4 (Evrensel: H.264/AAC)`, `MKV (Orijinal)`, `Ses (M4A / MP3)` ve `Akıllı / Hızlı / Nazik` hız profilleri + isteğe bağlı global bant genişliği limiti.
- **Otomatik Araç Kurulumu & Güncelleme:** `yt-dlp.exe`, `ffmpeg.exe` ve `ffprobe.exe` araçlarını resmi kaynaklardan SHA-256 doğrulamasıyla `%LOCALAPPDATA%\Vela\bin\` altına kurar; tek tıkla `yt-dlp.exe -U` günceller ve alt süreçleri Windows Job Object ile güvenle temizler.
- **Obsidian Studio / Paper Studio Arayüz:** Koyu ve açık tema, `tabular-nums` canlı hız/yüzde takibi, 16:9 küçük resimler, satır içi dosya adı düzenleme, teknik detay çekmecesi, sistem tepsisi, bildirimler ve tek-örnek (Single Instance) desteği.
- **Portsuz Tarayıcı Köprüsü (`vela-bridge`):** Açık yerel HTTP portu veya eşleştirme anahtarı olmadan Chrome / Edge / Chromium MV3 eklentisinden Native Messaging ile doğrudan akış aktarımı, manifest dışı harici sidecar altyazı (`.vtt`/`.srt`/`<track>`) yakalama, erken DRM tespiti ve hassas alan adı gizlilik koruması.

---

## Hızlı Kurulum (Windows)

1. **Releases** sayfasından `Vela-v1.3.0-windows-x64.zip` paketini indirin ve sabit bir klasöre (ör. `C:\Uygulamalar\Vela`) çıkarın (`Vela.exe` ve `vela-bridge.exe` aynı klasörde kalmalıdır).
   - **Sürüm paketleri:** `Vela-v1.3.0-windows-x64.zip` (yalnızca hazır `Vela.exe`, `vela-bridge.exe` ve `extension/`), `Vela-v1.3.0-full-windows-x64.zip` (hazır ikililer + eklenti + tüm kaynak kod ve dokümanlar tek pakette), `Vela-v1.3.0-source.zip` (yalnızca temiz kaynak kodu).
2. **`Vela.exe`** dosyasını çalıştırın; ilk açılışta sağ üstteki **"Araçları Kur"** butonuna tıklayarak `yt-dlp`, `ffmpeg` ve `ffprobe` araçlarını kurun.
3. **Tarayıcı Eklentisi (İsteğe Bağlı):**
   - Tarayıcıda `chrome://extensions` adresini açıp **Geliştirici Modu**'nu etkinleştirin.
   - **Paketlenmemiş öğe yükle** ile paketteki [`extension/`](./extension) klasörünü seçin ve oluşan 32 karakterlik Kimliği (ID) kopyalayın.
   - Vela → **Ayarlar → Tarayıcı Köprüsü** alanına kimliği yapıştırıp **Köprüyü Kaydet** deyin.

---

## Depo ve Mimari Yapısı

| Klasör / Crate | Sorumluluk |
|---|---|
| [`crates/vela-core`](./crates/vela-core) | Saf domain kuralları, `JobState` durum makinesi, HLS/DASH manifest ayrıştırıcı, köprü protokolü ve güvenlik değişmezleri (sıfır I/O, `#![forbid(unsafe_code)]`) |
| [`crates/vela-store`](./crates/vela-store) | SQLite WAL veritabanı, görev/segment checkpoint'leri, ayarlar ve `bridge_inbox` |
| [`crates/vela-tools`](./crates/vela-tools) | SHA-256 doğrulamalı araç kurucu, `yt-dlp` çözümleyici, `ffmpeg` tek geçişli muxer, `ffprobe` doğrulayıcı ve Windows Job Object |
| [`crates/vela-engine`](./crates/vela-engine) | Başsız görev orkestrasyonu, HLS/DASH/HTTP Range indirici, Token-Bucket regülatör ve kurtarma |
| [`crates/vela-bridge`](./crates/vela-bridge) | Chrome Native Messaging host ikilisi (`vela-bridge.exe`) ve Windows HKCU kayıt yardımcısı |
| [`crates/vela-app`](./crates/vela-app) | İnce Tauri v2 masaüstü kabuğu, IPC komutları, dönüşümlü loglama (`vela.log`), tepsi ve bildirimler |
| [`ui/`](./ui) | Svelte 5 + TypeScript + Vite masaüstü arayüzü |
| [`extension/`](./extension) | İnce Chrome MV3 tarayıcı eklentisi (`background.js`, `page-hook.js`, `popup`) |

### Geliştirici ve Mimari Dokümanları

- [`AGENTS.md`](./AGENTS.md) — AI Agent anayasası, okuma sırası ve zorunlu doğrulama kapıları
- [`docs/01-LESSONS-AND-EDGE-CASES.md`](./docs/01-LESSONS-AND-EDGE-CASES.md) — Gerçek dünya uç durumları ve ölçüm dersleri
- [`docs/02-SPEC.md`](./docs/02-SPEC.md) — Ürün sözleşmesi, kabul kriterleri ve tema token'ları
- [`docs/03-ARCHITECTURE-AND-ADRS.md`](./docs/03-ARCHITECTURE-AND-ADRS.md) — Crate DAG sınırları ve ADR kayıtları
- [`docs/04-DATA-AND-STATE.md`](./docs/04-DATA-AND-STATE.md) — SQLite şeması, durum makinesi ve sınır tipleri
- [`docs/05-GUARDRAILS.md`](./docs/05-GUARDRAILS.md) — Kod kalitesi, test-first ve güvenlik kuralları
- [`docs/06-EXECUTION-PLAN.md`](./docs/06-EXECUTION-PLAN.md) — Fazlı uygulama planı (Faz 0–5)

---

## Kaynak Koddan Derleme (Windows PowerShell)

```powershell
# Arayüz doğrulama ve derleme
npm.cmd --prefix ui run check
npm.cmd --prefix ui run build

# Rust testleri ve lint
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Release ikilileri (Vela.exe için custom-protocol zorunludur)
cargo build --release -p vela-bridge
cargo build --release -p vela-app --features tauri/custom-protocol
```

---

## Lisans

[MIT](./Cargo.toml)
