# Vela

**Vela**, DRM'siz video ve ses akışlarını hız düşmeden, ses takılmadan ve yarım kalmadan indiren **Rust + Tauri v2 + Svelte 5** tabanlı native Windows ve Linux (x86_64) masaüstü medya indiricisidir.

> **Sürüm:** `v1.3.0` · **Mimari:** Portsuz Masaüstü + Chrome MV3 Native Messaging Köprüsü

---

## Öne Çıkan Özellikler

- **Yüksek Hızlı Rust HTTP/2 Aktarım Çekirdeği:** HLS (`.m3u8`, AES-128 dahil), DASH (`.mpd`) ve paralel çok parçalı HTTP Range (`HTTP 206`) akışlarını tek bağlantı havuzunda yönetir.
- **Çift Eksenli Eşzamanlılık + Token-Bucket RPS Regülatörü:** Video ve ses akışları birbirini kilitlemeden bağımsız hız sınırlarıyla paralel indirilir.
- **SQLite WAL Checkpoint & Çökme Kurtarma:** Gerçek Duraklat / Devam Et ve kapanma sonrası devam etmede tamamlanmış parçaların `%0`'ı tekrar indirilir.
- **Format ve Hız Profilleri:** `MP4 (Evrensel: H.264/AAC)`, `MKV (Orijinal)`, `Ses (M4A / MP3)` ve `Akıllı / Hızlı / Nazik` hız profilleri + isteğe bağlı global bant genişliği limiti.
- **Otomatik Araç Kurulumu & Güncelleme:** `yt-dlp`, `ffmpeg` ve `ffprobe` araçlarını resmi kaynaklardan SHA-256 doğrulamasıyla Windows'ta `%LOCALAPPDATA%\Vela\bin\`, Linux'ta `~/.local/share/Vela/bin` altına kurar; tek tıkla `yt-dlp -U` günceller ve alt süreç gruplarını Windows Job Object / Unix süreç grubu ile güvenle temizler.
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

## Hızlı Kurulum (Linux x86_64)

1. **Releases** sayfasından [**Vela-v1.3.0-linux-x64.tar.gz**](../../releases/latest/download/Vela-v1.3.0-linux-x64.tar.gz) paketini (ve isterseniz doğrulama için [`.sha256`](../../releases/latest/download/Vela-v1.3.0-linux-x64.tar.gz.sha256) dosyasını) indirin ve bir klasöre çıkarın (`Vela` ve `vela-bridge` aynı klasörde kalmalıdır):

   ```bash
   mkdir -p ~/.local/opt/vela
   tar -xzf Vela-v1.3.0-linux-x64.tar.gz --strip-components=1 -C ~/.local/opt/vela
   sha256sum -c Vela-v1.3.0-linux-x64.tar.gz.sha256 --ignore-missing
   ```

2. **`~/.local/opt/vela/Vela`** dosyasını çalıştırın; ilk açılışta sağ üstteki **"Araçları Kur"** butonuna tıklayarak `yt-dlp`, `ffmpeg` ve `ffprobe` araçlarını `~/.local/share/Vela/bin/` altına kurun. Veritabanı, kayıtlar ve köprü manifesti `~/.local/share/Vela/`, ayarlar `~/.config/` altında XDG kurallarına uygun tutulur; varsayılan indirme klasörü XDG indirme dizini (`~/İndirilenler` / `~/Downloads`) altındaki `Vela` klasörüdür.
3. **Tarayıcı Eklentisi (İsteğe Bağlı):**
   - `chrome://extensions` (Chrome/Chromium) veya `edge://extensions` adresini açıp **Geliştirici Modu**'nu etkinleştirin.
   - **Paketlenmemiş öğe yükle** ile paketteki `extension/` klasörünü seçin ve oluşan 32 karakterlik Kimliği (ID) kopyalayın.
   - Vela → **Ayarlar → Tarayıcı Köprüsü** alanına kimliği yapıştırıp **Köprüyü Kaydet** deyin (manifestler `~/.config/{google-chrome,chromium,BraveSoftware/Brave-Browser,microsoft-edge}/NativeMessagingHosts/` altına yazılır).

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

## Kaynak Koddan Derleme

### Windows (PowerShell)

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

### Linux (Bash)

Sistemde Tauri/WebKitGTK geliştirme paketleri (`libwebkit2gtk-4.1-dev`, `libgtk-3-dev`, `libayatana-appindicator3-dev`, `libxdo-dev`, `librsvg2-dev`, `patchelf`) ve Node.js bulunmalıdır.

```bash
# Arayüz doğrulama ve derleme
npm --prefix ui run check
npm --prefix ui run build

# Rust testleri ve lint
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
node --test extension/tests/*.test.js

# Release ikilileri (çıktı: target/release/Vela ve target/release/vela-bridge)
cargo build --release -p vela-bridge
cargo build --release -p vela-app --features tauri/custom-protocol
```

---

## Kaldırma ve Sorun Giderme

### Kaldırma

1. Tarayıcı köprüsünü kaldırmak için Vela → **Ayarlar → Tarayıcı Köprüsü → Kaydı Kaldır** (veya `vela-bridge --unregister`) komutunu çalıştırın ve `chrome://extensions` üzerinden **Vela Video Köprüsü** eklentisini kaldırın.
2. Uygulama klasörünü (Linux: `~/.local/opt/vela`, Windows: çıkardığınız klasör) silin.
3. İsterseniz veritabanı, log ve indirilen araç dosyalarını temizleyin (Linux: `~/.local/share/Vela`, Windows: `%LOCALAPPDATA%\Vela`). İndirilen videolarınız `Downloads/Vela` klasöründe korunur.

### Sorun Giderme

- **Eklenti "Kayıtsız" görünüyor:** `Vela` ve `vela-bridge` ikililerinin aynı klasörde (Linux'ta çalıştırma izinli) olduğunu doğrulayın, `chrome://extensions` üzerindeki 32 karakterlik kimliği Vela → **Ayarlar → Tarayıcı Köprüsü** alanına yeniden kaydedin veya `vela-bridge --status` çıktısını kontrol edin.
- **Araçlar kurulamıyor / eski sürüm:** Vela içinden **Araçları Kur** veya **yt-dlp Güncelle** düğmesini kullanın. Ayrıntılar için **Ayarlar → Kayıt Klasörünü Aç** (`vela.log`) dosyasını inceleyin; günlükler URL sorgu dizilerini, çerezleri ve yetki başlıklarını otomatik olarak maskeler.
- **Sürüm yükseltme / geri alma:** Büyük sürüm yükseltmesinden önce hem Vela hem `vela-bridge` kapalıyken `vela.db` dosyasının yedeğini alın. Eski sürüme dönüş yalnızca uyumlu veritabanı yedeği ile birlikte yapılmalıdır.

---

## Lisans

[MIT](./Cargo.toml)
