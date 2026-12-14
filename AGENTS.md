# Vela — AI Agent Anayasası

Bu dosya, bu depoda çalışan her AI kodlama oturumu için bağlayıcı kuralları tanımlar.

## 1. Zorunlu Okuma Sırası (Kodlamadan Önce)
Her oturum veya faz başında aşağıdaki dosyaları sırayla oku:
1. `docs/01-LESSONS-AND-EDGE-CASES.md` (Gerçek dünya uç durumları ve ölçüm dersleri)
2. `docs/02-SPEC.md` (Amaç, ölçülebilir kriterler, kapsam dışı sınırlar)
3. `docs/03-ARCHITECTURE-AND-ADRS.md` (Mimari kararlar ve crate sınırları)
4. `docs/04-DATA-AND-STATE.md` (SQLite şeması, durum makinesi, sınır tipleri)
5. `docs/05-GUARDRAILS.md` (Yasaklar ve güvenlik kuralları)
6. `docs/06-EXECUTION-PLAN.md` (Aktif fazın Bitti Tanımı)

## 2. Kırılmaz Kurallar
1. **Tek Faz / Tek Dilim:** Yalnızca `docs/06-EXECUTION-PLAN.md` içindeki onaylı aktif fazı uygula. Sonraki faza kullanıcı onayı olmadan geçme.
2. **Önce Test, Sonra Kod:** Her yeni iş mantığı ve bug fix için önce başarısız olan birim/entegrasyon testini yaz, ardından kodu yaz.
3. **Yama Değil Kök Neden:** Başarısız olan test veya yavaşlık karşısında mevcut fonksiyonun içine `if`, `sleep`, ekstra retry veya sayaç yaması yığma. Kök nedeni bul; mimari varsayım yanlışsa DUR, önce ilgili ADR/Spec güncellemesini öner.
4. **Dosya ve Fonksiyon Boyutu:**
   - Kaynak kod dosyaları hedef `<= 350` satır, **kesin üst sınır `400` satır**. Sınırı aşan dosya yeni sorumluluk modülüne bölünür.
   - Fonksiyonlar tek amaçlı ve `<= 60` satır hedeflenir.
5. **Katı Crate Bağımlılık Yönü (DAG):**
   - `vela-core`: Sıfır I/O, sıfır ağ, sıfır dosya sistemi, sıfır UI. `#![forbid(unsafe_code)]`.
   - `vela-store` → `vela-core`
   - `vela-tools` → `vela-core`
   - `vela-engine` → `vela-core`, `vela-store`, `vela-tools`
   - `vela-app` → tüm alt crate'ler (hiçbir alt crate `vela-app`'i veya Tauri'yi bilemez).
6. **Sade İdiomatik Rust:** Gereksiz `'a` lifetime karmaşası, karmaşık makro ve gereksiz `async_trait` kullanma. Sahipli tipler (`String`, `PathBuf`, `Arc`) ve `tokio::sync::mpsc` / `watch` kanalları tercih et. Üretim kodunda `unwrap()` / `expect()` yasaktır.
7. **Tekerleği Yeniden İcat Etme:**
   - Site extractor yazma → `yt-dlp.exe` kullan (`--dump-single-json` veya yedek indirme).
   - Kendi muxer/demuxer'ını yazma → `ffmpeg.exe` / `ffprobe.exe` kullan.
   - Dış araçlara monkey-patch, Python runtime gömme veya yerel HTTP köprü sunucusu açma YASAK.
8. **Tek Doğruluk Kaynağı:** Manifest analizi, ad temizleme, format kuralları ve renk token'ları iki yerde kopyalanmaz (`vela-core` ve `tokens.css` tek kaynaktır).

## 3. Zorunlu Doğrulama Kapısı (Her Dilim Sonunda)
Bitirdim demeden önce aşağıdakilerin tamamı hatasız geçmelidir:
- `cargo fmt --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- UI varsa: `npm.cmd run check` (veya `svelte-check`) + `npm.cmd run build`
- Release binary derlemesi (asla `custom-protocol` olmadan derleme!): önce `npm.cmd --prefix ui run build`, ardından `cargo build --release -p vela-app --features tauri/custom-protocol`
- Satır sayısı denetimi: hiçbir `.rs`, `.ts`, `.svelte` dosyası `400` satırı geçmemeli.
- Doğrulama çıktılarını raporla ve **DUR**.
