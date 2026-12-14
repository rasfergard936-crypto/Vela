# 05 — Mühendislik Anayasası ve Korkuluklar (Guardrails)

Bu dosya, projenin 6 ay sonra tekrar spagettiye dönüşmesini mekanik olarak engelleyen bağlayıcı kurallar listesidir.

---

## 1. Yapısal Sınırlar (Anti-Spagetti)

1. **Dosya Satır Limiti:**
   - Hedef: `<= 350` satır.
   - **Kesin üst sınır: `400` satır** (test dosyaları hariç). Bir dosya `400` satıra yaklaşırsa o modül tek sorumluluğunu aşmış demektir → hemen parçalanır.
2. **Fonksiyon Boyutu ve İç İçe Geçme:**
   - Fonksiyonlar `<= 60` satır ve sığ iç içe geçme (`early return`) hedefler.
3. **Tek Yönlü Bağımlılık (DAG):**
   - `vela-core` hiçbir I/O/network crate'i alamaz (`std::fs`, `tokio`, `reqwest`, `rusqlite` yasak).
   - `vela-engine` doğrudan Tauri penceresine dokunamaz.
   - `ui/` tarafı iş mantığı (manifest parsing, hız hesabı, dosya adı temizleme) içeremez; yalnızca Rust'ın gönderdiği durumu render eder.

---

## 2. Rust Güvenlik & AI-Sağlamlık Standartları

1. **Sıfır `unsafe`:** `vela-core`, `vela-store`, `vela-engine` ve `vela-bridge` crate'lerinin başında `#![forbid(unsafe_code)]` bulunur. (Yalnızca Windows Job Object / Win32 FFI ihtiyacı `vela-tools` içinde dar, izole tek bir `win_job.rs` dosyasında tutulur ve her `unsafe` çağrısının üstünde `// SAFETY:` yorumu zorunludur.)
2. **Üretimde Panik Yasak:** Testler dışında `unwrap()`, `expect()`, `panic!()`, `todo!()` kullanılmaz (`clippy::unwrap_used` uyarısı açık). Kütüphane crate'leri `thiserror` ile tipli hata döndürür.
3. **Karmaşıklık Yasağı (Grug Kuralı):**
   - Gereksiz `'a` lifetime parametreleri, derin generic sınırları, karmaşık `macro_rules!` veya `async_trait` yazma.
   - İletişim için basit `tokio::sync::mpsc` / `watch` kanalları ve `Arc` kullan.
4. **Clippy Sıfır Tolerans:** `cargo clippy --workspace --all-targets -- -D warnings` her zaman 0 uyarı ile geçmelidir.

---

## 3. Güvenlik Korkulukları

1. **İkili İndirme (`yt-dlp`, `ffmpeg`, `ffprobe`):** Yalnızca sabit izinli resmi `https://` hostlarından indirilir; çalıştırmadan önce `SHA-256` sabit-zamanlı karşılaştırma ile doğrulanır.
2. **Manifest Zırhı:** Tüm M3U8 ve DASH MPD girdileri `vela-core::manifest` içinden geçmeden işlenmez (`file://`, `concat:`, `pipe:`, `<!DOCTYPE`, `<!ENTITY` kesin ret).
3. **Origin-Scoped Başlıklar:** `Authorization` ve `Cookie` yönlendirmelerde veya farklı origin'deki CDN'lere **asla** sızdırılmaz.
4. **Alt Süreç Yaşam Döngüsü:** Tüm `ffmpeg.exe` ve `yt-dlp.exe` alt süreçleri Windows Job Object (`KILL_ON_JOB_CLOSE`) içine bağlanır; Vela kapansa veya çökse bile arkada yetim süreç kalmaz.

---

## 4. Süreç & Yama Önleme Disiplini

1. **Test-First:** Her yeni durum geçişi, manifest kuralı, hız regülatörü davranışı veya hata düzeltmesi önce başarısız olan birim/entegrasyon testiyle sabitlenir.
2. **Yama Yasak, Kök Neden Şart:** Bir test veya gerçek indirme başarısız olursa mevcut fonksiyonun içine ekstra `if`, `sleep` veya "bir kez daha dene" yaması atmak YASAKTIR. Kök neden teşhis edilir; gerekirse `docs/03` veya `docs/04` güncellenip temiz çözülür.
3. **Erken Soyutlama Yasak:** Aynı desen somut olarak en az 3 yerde tekrarlanmadan genel trait/framework yazma.
4. **Bağlam Hijyeni:** Her büyük faz arasında veya sohbet uzadığında bağlam tazelenir (`/compact` veya yeni oturum + `AGENTS.md` + `docs/` okuma).

---

## 5. Her Faz/Dilim Sonu Zorunlu Kapı Kontrolü

Bir faz "bitti" sayılmadan önce şu 6 kontrol **bizzat çalıştırılıp** çıktısı raporlanmalıdır:
1. `cargo fmt --check` → 0 fark.
2. `cargo clippy --workspace --all-targets -- -D warnings` → 0 uyarı.
3. `cargo test --workspace` → tüm testler geçer, atlanan/gevşetilen assertion yok.
4. UI eklendiyse: `npm.cmd run check` ve `npm.cmd run build` → 0 hata.
5. Release binary (`Vela.exe`): önce `npm.cmd --prefix ui run build`, ardından `cargo build --release -p vela-app --features tauri/custom-protocol` (bayraksız `cargo build --release` dev modunda `localhost:5173` açar, YASAK).
6. Satır sayısı denetimi: hiçbir `.rs`, `.ts`, `.svelte` dosyası `400` satırı aşmamış olmalı.
