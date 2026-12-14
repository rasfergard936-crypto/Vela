# Vela

> **Durum:** Mimari Sözleşme & Planlama Fazı (Kod henüz yazılmadı — kullanıcı onayı bekleniyor)

**Vela**, tarayıcıdan veya doğrudan bağlantıdan erişilen DRM'siz video ve ses akışlarını; kendini kanıtlamış dış araçların gücü (`yt-dlp`, `ffmpeg`, `ffprobe`) ve kararlı bir **Rust HTTP/2** segment aktarım çekirdeğiyle, hız düşmeden ve ses takılmadan bilgisayara indiren native Windows masaüstü uygulamasıdır.

*(Adı Latince "yelken" anlamına gelen **Vela**'dan gelir; kesintisiz, sarsıntısız akışı simgeler. Tüm ikili, veri yolu ve kimlikler temiz biçimde `vela-*`, `%LOCALAPPDATA%\Vela` ve `Vela.exe` olarak adlandırılır.)*

---

## Çekirdek-Öncelikli Felsefe

1. **Tekerleği Yeniden İcat Etme:**
   - Site çözümleme (YouTube, X, Instagram, TikTok, Vimeo vb.) ve egzotik protokoller → resmi **`yt-dlp.exe`** sidecar.
   - Birleştirme (mux), ses çıkarımı ve hızlı kapsayıcı kontrolü → resmi **`ffmpeg.exe`** & **`ffprobe.exe`** sidecar.
2. **Sadece Akış Aktarım Çekirdeğini Sahiplen:**
   - Eski sistemdeki kronik yavaşlama ve ses takılmalarının ana kaynağı Python/HTTP1.1 parça indiricisi ve aşırı karmaşık regülatördü.
   - **Vela**, HLS/DASH ve doğrudan Range akışlarını tek bağlantı havuzu üzerinden **HTTP/2 multiplexing** + **Çift Eksenli (Eşzamanlılık + Token-Bucket RPS) regülatör** + **SQLite segment checkpoint** ile yönetir.
3. **Sözleşme Önce Gelir (Spec-Driven):**
   - Hiçbir uygulama kodu `docs/` altındaki mimari sözleşmeler, veri/durum makinesi ve korkuluklar onaylanmadan yazılmaz.

---

## Teknoloji Yığını

- **Masaüstü Kabuğu & Çekirdek:** Rust + Tauri v2 (`tokio`, `reqwest`, `m3u8-rs`, `dash-mpd`, `aes`, `rusqlite`)
- **Arayüz (UI):** Svelte 5 + TypeScript (Obsidian Studio / Paper Studio tasarım sistemi)
- **Dış Araçlar (Sidecar):** `yt-dlp.exe`, `ffmpeg.exe`, `ffprobe.exe` (SHA-256 doğrulamalı otomatik kurulum)
- **Gelecek Tarayıcı Köprüsü (Faz 4):** Chrome MV3 eklentisi + Portsuz/Anahtarsız Chrome Native Messaging (`vela-bridge`)

---

## Doküman Haritası

| Dosya | İçerik |
|---|---|
| [`AGENTS.md`](./AGENTS.md) | AI Agent Anayasası — zorunlu okuma sırası, dosya/bağımlılık limitleri, doğrulama kapıları |
| [`docs/01-LESSONS-AND-EDGE-CASES.md`](./docs/01-LESSONS-AND-EDGE-CASES.md) | Eski StreamVault v3.5.1 projesinden kurtarılan kök nedenler, anti-pattern'ler ve gerçek dünya uç durumları |
| [`docs/02-SPEC.md`](./docs/02-SPEC.md) | Tek Doğruluk Kaynağı: V1 çekirdek kapsamı, ölçülebilir kabul kriterleri, Non-Goals ve UI/UX renk sözleşmesi |
| [`docs/03-ARCHITECTURE-AND-ADRS.md`](./docs/03-ARCHITECTURE-AND-ADRS.md) | "İki Kez Tasarla" kıyaslamaları, ADR-001..006 ve Cargo workspace bağımlılık kuralları |
| [`docs/04-DATA-AND-STATE.md`](./docs/04-DATA-AND-STATE.md) | SQLite WAL şeması, katı `JobState` durum makinesi, monotonik ilerleme formülü ve sınır tipleri |
| [`docs/05-GUARDRAILS.md`](./docs/05-GUARDRAILS.md) | Kod kalitesi, güvenlik, test-first, kök neden disiplini ve faz sonu kapı kuralları |
| [`docs/06-EXECUTION-PLAN.md`](./docs/06-EXECUTION-PLAN.md) | Ön Hazırlık (Pre-Flight) + Faz 0 (Spike) → Faz 5 arası dur/onay kapılı uygulama planı |

---

## Makine Ön Kontrol Özeti (Gözlemlenen Durum)

Faz 0 (Spike) başlamadan önce yapılan gerçek ortam kontrolünde tespit edilenler:
- **Hazır olanlar:** `Node.js v26.15.0`, `winget` (`AppData\Local\Microsoft\WindowsApps\winget.exe`).
  - *Not:* PowerShell'de script politikası nedeniyle `npm.ps1` engelli (`npm.cmd` çalışır veya `RemoteSigned` politikası gerekir).
- **Pre-Flight aşamasında kurulması gerekenler:** `rustup` (MSVC toolchain: `rustc`, `cargo`), Visual Studio Build Tools (C++ masaüstü iş yükü / linker), `Git`, ve doğrulama için `ffmpeg`/`ffprobe`/`yt-dlp` araçları.
