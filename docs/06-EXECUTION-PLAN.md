# 06 — Risk-Öncelikli Fazlı Uygulama Planı (Dur/Onay Kapılı)

> **Altın Kural:** Her fazın sonunda **DUR** kapısı vardır. Aktif fazın Bitti Tanımı (DoD) gerçek komut ve ölçümlerle kanıtlanıp kullanıcı onay vermeden bir sonraki faza **kesinlikle geçilmez.**

---

## Ön Hazırlık (Pre-Flight): Geliştirme Ortamını Kurma

Mevcut makinede yapılan gerçek ortam kontrolü:
- **Hazır:** `Node.js v26.15.0`, `winget`. *(Not: PowerShell execution policy nedeniyle `npm.ps1` engelli; komutlarda `npm.cmd` kullanılacak veya kullanıcı isterse `CurrentUser` için `RemoteSigned` açılacak.)*
- **Kurulması Gerekenler:**
  1. **Git** (`winget install --id Git.Git -e`)
  2. **Visual Studio Build Tools 2022 (C++ ile Masaüstü Geliştirme / MSVC Linker + Windows SDK)** — Rust'ın Windows'ta native `.exe` derlemesi için şarttır.
  3. **Rustup (MSVC toolchain)** (`winget install --id Rustlang.Rustup -e` veya resmi `rustup-init.exe`)
- **Pre-Flight Bitti Tanımı:**
  - `rustc --version`, `cargo --version`, `git --version`, `node -v`, `npm.cmd -v` hatasız döner.
  - `C:\Users\halil\Projects\Vela` içinde `git init` yapılır ve ilk commit olarak yalnızca mimari dokümanlar (`README.md`, `AGENTS.md`, `docs/*`) kaydedilir.

---

## FAZ 0 — İzli Mermi / Spike (Çekirdek İndirme Motoru Kanıtı)

**Amaç:** Tek satır UI veya Tauri kodu yazmadan, sadece **çekirdek sorunun (hızlı başlayıp sonra yavaşlama ve küçük ses segmentlerinin 429'da takılması)** kökünden çözüldüğünü gerçek yerel HTTP/2 simülasyonuyla kanıtlamak.

- **Oluşturulacak Minimal Yapı:**
  - Kök `Cargo.toml` (workspace), `crates/vela-core`, `crates/vela-engine`.
  - `vela-core`: `SafeHttpUrl`, `ValidatedManifest` (M3U8 parser + güvenlik filtresi + CODECS-eksik HLS düzeltmesi), `JobState` durum makinesi.
  - `vela-engine`: `reqwest` HTTP/2 havuzu, Çift Eksenli Eşzamanlılık + Token-Bucket RPS regülatörü (`Video` ve `Audio` kovaları ayrı), AES-128 segment çözme, paralel segment kuyruğu (Head-of-Line blocking yok), segment bazlı yeniden deneme.
- **Zorunlu Spike Testi (Localhost Mock HTTP/2 CDN):**
  - Aynı host üzerinden servis veren yerel bir HTTP/2 test sunucusu:
    - `100 × 0.5–2.5 MB` VBR video segmenti + `100 × 40–120 KB` ses segmenti.
    - Host başına sert **12 req/s** rate limit → aşılırsa `HTTP 429` + `Retry-After: 2`.
    - Rastgele %5 bağlantı sıfırlama hatası simülasyonu.
- **Faz 0 Bitti Tanımı (DoD):**
  1. Video ve ses eşzamanlı indirilirken **0 takılma / 0 kalıcı donma** yaşanır; tüm 200 segment bayt doğrulamalı olarak iner.
  2. Ses akışı testere dişi donmaya girmeden kendi Token-Bucket tavanında pürüzsüz tamamlanır.
  3. Raporlanan ilerleme `0.0% → 100.0%` arasında **tek bir kez bile geri zıplamaz**.
  4. Örnek segmentler `ffmpeg` ile tek geçişte birleştirilebilir (varsa yerel `ffmpeg.exe` ile doğrulanır).
  5. `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test` hepsi geçer.
- **DUR KAPISI 0:** Spike performans sonuçlarını kullanıcıya sun ve **onay bekle**.

---

## FAZ 1 — Yürüyen İskelet (Walking Skeleton)

**Amaç:** Tüm katmanları (UI → Tauri IPC → Engine → SQLite → Tools → `.exe` paketleme) uçtan uca bağlayan en ince çalışan sürümü ayağa kaldırmak.

- **Kapsam:**
  - `crates/vela-store`: SQLite WAL veritabanı + v1 migration.
  - `crates/vela-tools`: SHA-256 doğrulamalı otomatik araç kurucu (`yt-dlp.exe`, `ffmpeg.exe`, `ffprobe.exe` → `%LOCALAPPDATA%\Vela\bin\`), Windows Job Object sarmalayıcısı (`KILL_ON_JOB_CLOSE`), `yt-dlp --dump-single-json` çözümleyici, tek geçişli `ffmpeg` muxer, hızlı (<1s) `ffprobe` doğrulayıcı.
  - `crates/vela-app` + `ui/` (Svelte 5 + TypeScript): Minimal Obsidian Studio temalı tek sayfa (URL yapıştır → Çözümle → İndir → Canlı İlerleme → Tamamlandı + Klasörde Göster).
- **Faz 1 Bitti Tanımı (DoD):**
  1. Temiz klasörden tek URL (ör. YouTube veya HLS test akışı) yapıştırılıp indirildiğinde video+ses birleşmiş oynatılabilir dosya oluşur.
  2. `npm.cmd run build` ve `cargo tauri build` hatasız gerçek `Vela.exe` üretir.
  3. Tüm korkuluk testleri (`fmt`, `clippy`, `test`, dosya `< 400` satır) geçer.
- **DUR KAPISI 1:** Kullanıcı gerçek `Vela.exe`'yi bizzat çalıştırıp test eder ve onaylar.

---

## FAZ 1.5 — Sözleşme Hizalama & Gözlemlenebilirlik

**Amaç:** Faz 2 protokollerini (HTTP Range, DASH, Fallback, Crash-Resume) yazmaya başlamadan önce, Faz 1 gerçek kullanıcı testinde tespit edilen 5 temel sözleşme/mimari eksiği yama atmadan kökünden hizalamak. Yeni özellik eklenmez.

- **Kapsam (Yalnızca 5 Temel Düzeltme):**
  1. **DAG Hizalama (Orkestrasyon Taşıma):** `crates/vela-app/src/pipeline.rs` ve `download_stage.rs` içindeki başsız görev orkestrasyonunu `docs/03-ARCHITECTURE-AND-ADRS.md` DAG kuralına uygun şekilde `crates/vela-engine` altına taşı (`vela-app` yalnızca ince Tauri komut + olay köprüsü kalır).
  2. **Gerçek İlerleme & Hız Sözleşmesi:** `DownloadProgress` yapısına `downloaded_bytes: u64` ve `total_bytes_est: Option<u64>` alanlarını ekle; `downloaded_bytes: 0` sabitini tamamen kaldır. Hız hesabını indirme başından beri toplam ortalama yerine gerçek **kayan pencere (son ~3 sn)** hızına geçir (`MonotonicProgressTracker` ile uyumlu).
  3. **`yt-dlp` JS Runtime & Gözlemlenebilirlik:** `vela-tools` içinde mevcut JS runtime'ını (`deno`, `node`, `bun`, `quickjs`) otomatik tespit edip `--js-runtimes` ile geçir; `--no-warnings` körlüğünü kaldır ve uyarıları yapısal loga yaz.
  4. **Kalıcı Dönüşümlü Log Dosyası:** `%LOCALAPPDATA%\Vela\logs\vela.log` dosyasına `tracing` ile yapısal loglama kur (hata/uyarı/durum geçişleri izlenebilir olsun).
  5. **Tek Kayıt = Tek Kart UI Temizliği:** `ui/src/App.svelte` içinde tamamlanan iş hem üstteki `activeJob` kartında hem alttaki `Son İndirmeler` listesinde iki kez görünmesin (tek kart + tek `Klasörde Göster`); tek dosyalı `native_direct` akışlarda yanıltıcı `Video: 0/1 · Ses: 0/1` yerine indirilen/toplam bayt (örn. `54.2 / 125.6 MB`) gösterilsin.
- **Faz 1.5 Bitti Tanımı (DoD):**
  1. Her 5 madde için önce test, sonra kod uygulanır (`DownloadProgress` bayt akışı, kayan pencere hızı, JS runtime argüman tespiti, headless `vela-engine` orkestratör testi, UI derleme).
  2. `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `npm.cmd run check`, `npm.cmd run build` ve `Vela.exe` release derlemesi hatasız geçer.
  3. Tüm kaynak dosyalar `<= 400` satır sınırında kalır.
  4. Gerçek `Vela.exe` testinde indirme sırasında canlı `MB / MB` görünür, tek `Klasörde Göster` çıkar ve `%LOCALAPPDATA%\Vela\logs\vela.log` kaydı oluşur.
- **DUR KAPISI 1.5:** Kullanıcı onayı olmadan Faz 2'ye geçilmez.

---

## FAZ 2 — Çekirdek Sağlamlaştırma (Tüm Akışlar, Kurtarma ve Format Profilleri)

**Amaç:** Çekirdeği gerçek dünyadaki her zorlu siteye ve çökme senaryosuna karşı zırhlamak.

- **Kapsam:**
  - DASH (`.mpd`) ayrıştırıcı + init/segment indirme desteği (`dash-mpd`).
  - Doğrudan HTTP Range çok parçalı indirici (büyük `.mp4`/`.webm` dosyaları için).
  - `yt-dlp.exe` otomatik yedek indirme yolu (Rust motorunun desteklemediği protokoller için, standart JSON progress parser ile).
  - Çökme/Kapatma sonrası SQLite segment checkpoint'inden kaldığı yerden devam (tamamlanmış segmentlerin %0'ı tekrar iner).
  - Format profilleri: `MP4 (Evrensel: H.264/AAC öncelikli)`, `MKV (Kayıpsız/Orijinal)`, `Ses (MP3/M4A)`.
  - İndirme hız profilleri (`Akıllı / Hızlı / Nazik`) + global bant genişliği tavanı + disk boş alan ön kontrolü.
  - Origin-scoped `Authorization` / `Cookie` yönlendirme zırhı + Windows yasak dosya/klasör doğrulamaları.
- **Faz 2 Bitti Tanımı (DoD):**
  - HLS, DASH, Direct MP4, `yt-dlp` fallback, Pause/Resume ve "process kill sonrası yeniden başlatma" entegrasyon testlerinin tamamı geçer.
- **DUR KAPISI 2:** Kullanıcı onayı.

---

## FAZ 3 — Obsidian Studio UI/UX ve Masaüstü Kalitesi

**Amaç:** Günlük kullanımda keyif veren, sıfır göz yoran, yüksek kaliteli arayüz ve Windows masaüstü entegrasyonu.

- **Kapsam:**
  - `tokens.css` (Obsidian Studio koyu + Paper Studio açık tema) ve `tabular-nums` tipografi.
  - Sol Kenar Çubuğu (`Hazır` · `İndirmeler` · `Arşiv`), canlı toplam hız, araç durumu, Ayarlar modalı (`yt-dlp.exe -U` tek tık güncelleme).
  - 16:9 thumbnail'li medya kartları, satır içi dosya adı düzenleme, açılır/kapanır teknik detay çekmecesi (segment/429 istatistikleri).
  - Sistem tepsisi (Tray — aktif indirme varken kapatınca tepsiye alma), Windows toast bildirimi, tek-örnek (Single Instance) pencere odaklama.
- **DUR KAPISI 3:** Görsel ve kullanım onayı.

---

## FAZ 4 — İnce Chrome MV3 Eklentisi ve Native Messaging (`vela-bridge`)

**Amaç:** Eski sistemdeki yerel HTTP portu + manuel 32 haneli anahtar sürtünmesini tamamen ortadan kaldırmak.

- **Kapsam:**
  - `crates/vela-bridge`: Chrome Native Messaging host ikilisi (stdin/stdout uzunluk-önekli JSON → SQLite/IPC ile Vela'ya güvenli aktarım).
  - `extension/`: ~350–400 satırlık ince MV3 eklentisi (`webRequest` + seçici `page-hook` + tek tıkla "İndir" popup'ı).
  - Bankacılık/e-posta/auth sitelerinde `page-hook` hariç tutma ve EME/DRM ön işaretleme.
  - Manifest çözümleme ve puanlama **yalnızca Rust çekirdeğinde** (`vela-core`) yapılır.
- **DUR KAPISI 4:** Chrome'dan tek tıkla yakalayıp indirme testi ve kullanıcı onayı.

---

## FAZ 5 — Çekirdek Sonrası Ek Özellikler (V1.1)

**Amaç:** Çekirdek ve eklenti kaya gibi oturduktan sonra yan özellikleri temiz biçimde eklemek.

- **Kapsam:**
  - Tek geçişli harici altyazı (`.vtt`/`.srt`) gömme (Türkçe öncelikli — çift disk yazımı olmadan doğrudan mux aşamasında).
  - Canlı yayın kaydı (`ffmpeg` ile nazik `'q'` sonlandırma ve yarım kayıt koruması).
  - İsteğe bağlı playlist seçici modalı.
