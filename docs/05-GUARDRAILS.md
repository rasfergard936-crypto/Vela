# 05 — Mühendislik Anayasası ve Korkuluklar (Guardrails)

Bu dosya, projenin 6 ay sonra tekrar spagettiye dönüşmesini mekanik olarak engelleyen bağlayıcı kurallar listesidir.

---

## 1. Yapısal Sınırlar (Anti-Spagetti & Anti-Parçalanma)

1. **Dosya Boyutu (Yumuşak Rehber — Yapay Bölme Yasak):**
   - Hedef: `<= 450–500` satır (test dosyaları hariç).
   - **Mekanik satır tavanı için yapay bölme YASAKTIR:** Bir dosyayı sırf satır sayısını düşürmek için ilgisiz başka bir dosyanın dibine fonksiyon atarak veya `*_helpers.rs` / `*_types.rs` çöp çekmecesi açarak bölmek yasaktır.
   - Bir modül gerçekten birden fazla sorumluluk taşıyorsa, düz dosya yığmak yerine anlamlı alt klasör/modül hiyerarşisine (`resolver/`, `transfer/`, `media/` gibi) ayrılır.
2. **Fonksiyon Boyutu, Parametre Sayısı ve İç İçe Geçme:**
   - Fonksiyonlar tek amaçlı, `<= 60–80` satır ve sığ iç içe geçme (`early return`) hedefler.
   - Yeni `#[allow(clippy::too_many_arguments)]` eklemek yasaktır; birlikte taşınan 4+ parametre için anlamlı bir context/options `struct` tanımlanır.
3. **Tek Yönlü Bağımlılık (DAG):**
   - `vela-core` hiçbir I/O/network crate'i alamaz (`std::fs`, `tokio`, `reqwest`, `rusqlite` yasak).
   - `vela-engine` doğrudan Tauri penceresine dokunamaz.
   - `ui/` tarafı iş mantığı (manifest parsing, hız hesabı, dosya adı temizleme) içeremez; yalnızca Rust'ın gönderdiği durumu render eder.
   - İç uygulama detayları gereksiz yere `pub mod` olarak dışarı açılmaz (`pub(crate)` tercih edilir).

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
3. **Origin-Scoped Başlıklar:** `Authorization` ve `Cookie` yönlendirmelerde veya farklı origin'deki CDN'lere **asla** sızdırılmaz; alt istek, altyazı indirme veya URL yenileme yolları üst isteğin `Cookie`/`Authorization` başlıklarını hedef URL'nin kendi origin'ine yeniden çıpalayamaz.
4. **Alt Süreç Yaşam Döngüsü:** Tüm `ffmpeg.exe` ve `yt-dlp.exe` alt süreçleri Windows Job Object (`KILL_ON_JOB_CLOSE`) içine bağlanır; Vela kapansa veya çökse bile arkada yetim süreç kalmaz.
5. **SSRF / Yerel Ağ Koruması:** Üretim ağ istekleri (DNS çözümlemesi sonrası dahil) loopback (`localhost`, `127.0.0.0/8`, `::1`), RFC 1918 / ULA özel aralıkları (`10/8`, `172.16/12`, `192.168/16`, `fc00::/7`) ve link-local/metadata/belirtilmemiş adreslere (`169.254.0.0/16`, `fe80::/10`, `0.0.0.0`) çıkamaz; yerel mock test sunucuları yalnızca açık test opt-in bayrağıyla izinlenir.
6. **Eklenti `MAIN` World Güven Sınırı:** Sayfa bağlamından (`MAIN` world) gelen `window.postMessage` sinyalleri güvenilmez girdi kabul edilir; `content.js` ve `background.js`, doğrulanmamış sayfa sinyallerine dayanarak URL, başlık veya dosya yolu kabul edemez.

---

## 4. Süreç & Yama Önleme Disiplini

1. **Test-First:** Her yeni durum geçişi, manifest kuralı, hız regülatörü davranışı veya hata düzeltmesi önce başarısız olan birim/entegrasyon testiyle sabitlenir.
2. **Yama Yasak, Kök Neden Şart:** Bir test veya gerçek indirme başarısız olursa mevcut fonksiyonun içine ekstra `if`, `sleep` veya "bir kez daha dene" yaması atmak YASAKTIR. Kök neden teşhis edilir; gerekirse `docs/03` veya `docs/04` güncellenip temiz çözülür. *(Sınırlı retry/backoff yalnızca gerçek OS veya protokol kök nedeni olduğunda ve testle sabitlenerek uygulanır. Mimari/şema/güvenlik sınırı değişmeyen küçük hata düzeltmeleri için `AGENTS.md` §2.1 Bugfix/Hotfix hızlı yolu kullanılır.)*
3. **Gereksiz Soyutlama ve Kopya Kod Dengesi:**
   - İhtiyaç yokken genel amaçlı framework/trait katmanı icat etme; **ancak** aynı iş mantığını (resolver, scheduler, kodek/DRM/dil sınıflandırması, alt süreç başlatma, atomic rename) ikinci kez yazmak yerine tek ortak yardımcıya/modüle taşı. Kopyala-yapıştır biriktirmek yasaktır.
   - Eklenti ve çekirdek arasında zorunlu olarak iki dilde tutulan kurallar (`extension/` ↔ `vela-core`: `privacy`, manifest sniffing, HLS parçalı VTT filtresi) ortak test vektörleri / parity testleriyle eşzamanlı tutulur.
4. **Bağlam Hijyeni:** Her büyük faz arasında veya sohbet uzadığında bağlam tazelenir (`/compact` veya yeni oturum + `AGENTS.md` + `docs/` okuma).
5. **Olumsuz / Düşmanca Sunucu Regresyon Testleri:** İndirme ve ayrıştırma testleri yalnızca temiz akış + 429/reset senaryolarını değil; HTTP 200 dönen HTML/JSON hata gövdelerini, 0-byte segmentleri, sahte başlıklı (PNG/GIF/ID3 önekli) MPEG-TS segmentlerini ve indirme ortasında süresi dolan token/anahtar yanıtlarını (`401`/`403`/`410`) da kapsar.

---

## 5. Her Faz/Dilim Sonu Zorunlu Kapı Kontrolü

Bir faz "bitti" sayılmadan önce şu 7 kontrol **bizzat çalıştırılıp** çıktısı raporlanmalıdır:
1. `cargo fmt --check` → 0 fark.
2. `cargo clippy --workspace --all-targets -- -D warnings` → 0 uyarı.
3. `cargo test --workspace` → tüm testler geçer, atlanan/gevşetilen assertion yok.
4. Eklenti değiştiyse: `node --test extension/tests/*.test.js` → 0 hata.
5. UI değiştiyse: `npm.cmd --prefix ui run check` ve `npm.cmd --prefix ui run build` → 0 hata (ve `ui/src/lib/` içindeki saf yardımcı fonksiyonlara eklenen yeni mantık birim testiyle kapsanır).
6. Bileşene bağlı release binary derlemesi:
   - `ui/` veya `crates/vela-app/` değiştiyse ya da sürüm/faz kapanışında: önce `npm.cmd --prefix ui run build`, ardından `cargo build --release -p vela-app --features tauri/custom-protocol` (bayraksız `cargo build --release` dev modunda `localhost:5173` açar, YASAK).
   - `crates/vela-bridge/` veya `crates/vela-core/src/bridge/` değiştiyse ya da sürüm/faz kapanışında: `cargo build --release -p vela-bridge`.
   - Yalnızca doküman, eklenti veya diğer kütüphane crate'leri değiştiğinde gereksiz `Vela.exe` release derlemesi şart değildir.
7. Kalite gözden geçirmesi: yeni `#[allow(clippy::too_many_arguments)]`, kopya iş mantığı veya ilgisiz dosyaya sığdırılmış fonksiyon yok.
