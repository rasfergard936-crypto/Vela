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
1. **Tek Faz / Tek Dilim (Yeni Özellikler) & Bugfix Hızlı Yolu (v1.2+):**
   - Yeni özellik ve mimari değişikliklerde yalnızca `docs/06-EXECUTION-PLAN.md` içindeki onaylı aktif fazı uygula; sonraki faza kullanıcı onayı olmadan geçme.
   - **Bugfix / Hotfix Hızlı Yolu:** Mimari, veritabanı şeması veya güvenlik sınırını değiştirmeyen kapsamı net hata düzeltmelerinde ayrı faz açmak gerekmez. Sıra: başarısız regresyon testi → kök neden düzeltmesi → etkilenen doğrulama kapıları. Düzeltme ADR/şema/güvenlik sınırı değiştiriyorsa önce ilgili dokümanı güncelle.
2. **Önce Test, Sonra Kod:** Her yeni iş mantığı ve bug fix için önce başarısız olan birim/entegrasyon testini yaz, ardından kodu yaz.
3. **Yama Değil Kök Neden:** Başarısız olan test veya yavaşlık karşısında mevcut fonksiyonun içine `if`, `sleep`, ekstra retry veya sayaç yaması yığma. Kök nedeni bul; mimari varsayım yanlışsa DUR, önce ilgili ADR/Spec güncellemesini öner. *(Sınırlı retry/backoff yalnızca gerçek OS veya protokol kök nedeni olduğunda — ör. Windows sharing violation, HTTP/2 `GOAWAY` — ve testle sabitlenerek eklenebilir.)*
4. **Dosya, Fonksiyon ve Modül Disiplini:**
   - **Fonksiyonlar** tek amaçlı ve `<= 60–80` satır hedeflenir; yeni `#[allow(clippy::too_many_arguments)]` eklenmez (ilgili parametreler anlamlı bir context/options `struct` içinde toplanır).
   - **Dosya boyutu yumuşak rehberdir (`<= 450–500` satır hedef):** Satır limiti tutturmak için yapay bölme, ilgisiz dosyanın dibine fonksiyon atma veya `*_helpers.rs` / `*_types.rs` çöp çekmecesi açma **YASAKTIR**. Bölünme gerekiyorsa gerçek sorumluluk sınırına göre alt klasör/modül (`resolver/`, `transfer/`, `media/` gibi) açılır.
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
8. **Tek Doğruluk Kaynağı & Kopya Kod Yasağı:** Manifest analizi, kodek/DRM/dil sınıflandırması, ad temizleme, alt süreç başlatma, atomic rename ve renk token'ları iki yerde kopyalanmaz (`vela-core` ve `tokens.css` tek kaynaktır). Aynı iş akışı (resolver, scheduler vb.) ikinci kez gerektiğinde kopyala-yapıştır yapmak yerine ortak yardımcı/modüle alınır.
   - **JS ↔ Rust Sınır Eşliği (Parity):** Tarayıcı eklentisinin Native Messaging öncesinde mecburen yerel olarak yürüttüğü kurallar (`extension/privacy.js` ↔ `crates/vela-core/src/bridge/privacy.rs`, manifest sniffing, HLS parçalı VTT filtresi) ortak test vektörleri / parity testleriyle eşzamanlı tutulur.

## 3. Zorunlu Doğrulama Kapısı (Her Dilim Sonunda)
Bitirdim demeden önce aşağıdakilerin tamamı hatasız geçmelidir:
- `cargo fmt --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- Eklenti değiştiyse: `node --test extension/tests/*.test.js`
- UI değiştiyse: `npm.cmd --prefix ui run check` + `npm.cmd --prefix ui run build` (ve saf mantık `ui/src/lib/` için birim testleri varsa çalıştırılır)
- **Bileşene bağlı release binary derlemesi** (asla `custom-protocol` olmadan derleme!):
  - `ui/` veya `crates/vela-app/` değiştiyse ya da sürüm/faz kapanışında: önce `npm.cmd --prefix ui run build`, ardından `cargo build --release -p vela-app --features tauri/custom-protocol`
  - `crates/vela-bridge/` veya `crates/vela-core/src/bridge/` değiştiyse ya da sürüm/faz kapanışında: `cargo build --release -p vela-bridge`
  - Yalnızca doküman, eklenti veya diğer kütüphane crate'leri değiştiğinde gereksiz `Vela.exe` release derlemesi şart değildir.
- Kod kalitesi denetimi: yeni `#[allow(clippy::too_many_arguments)]`, kopya-yapıştır iş mantığı veya ilgisiz dosyaya sığdırılmış fonksiyon bırakılmamalı.
- Doğrulama çıktılarını raporla ve **DUR**.
