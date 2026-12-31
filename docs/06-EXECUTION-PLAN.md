# 06 — Risk-Öncelikli Fazlı Uygulama Planı (Dur/Onay Kapılı)

> **Altın Kural:** Her fazın sonunda **DUR** kapısı vardır. Aktif fazın Bitti Tanımı (DoD) gerçek komut ve ölçümlerle kanıtlanıp kullanıcı onay vermeden bir sonraki faza **kesinlikle geçilmez.**

> **Güncel Not (v1.2+):** Aşağıdaki Faz 0–5.1 bölümleri tamamlanmış tarihsel kayıtlardır. v1.2 sonrası küçük hata düzeltmeleri için `AGENTS.md` §2.1'deki **Bugfix / Hotfix Hızlı Yolu** uygulanır. Eski faz DoD'larında geçen `<= 400` satır tavanı yerine geçerli dosya boyutu kuralı `AGENTS.md` §2.4'teki `<= 450–500` satır yumuşak rehberidir.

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

---

## FAZ 5.1 — Tarayıcı Köprüsü Harici (Sidecar) Altyazı Desteği (V1.2)

**Amaç:** `7movies.mn` (`embed.vidrift.net`) gibi manifest dışı sidecar `.vtt`/`.srt` veya `<track>` kullanan oynatıcılarda altyazıları kökünden yakalayıp mevcut `SubtitleSourcePlan::DirectUrl` → `subtitle_fetch` → `ffmpeg` mux hattına tek noktadan bağlamak (ADR-007).

> **Durum:** Tamamlandı (`v1.2.0` — Dilim 5.1-A, 5.1-B ve 5.1-C tüm doğrulama kapılarından geçti).

### Dilim 5.1-A — `vela-core` Saf Protokol + Doğrulama + Katalog Birleştirme
- **Önce Test:** `crates/vela-core/tests/bridge_subtitles_tests.rs`
  - `SafeHttpUrl` doğrulaması (`file:`, `data:`, `concat:`, `javascript:` ve `is_sensitive_url` kesin reddi).
  - Sert tavanlar: en fazla 24 altyazı, URL `<= 4096` bayt, etiket `<= 120` karakter.
  - HLS parçalı `.vtt` segment URL kalıplarının elenmesi.
  - Dil/ISO 639-2/Türkçe etiket normalizasyonu (`normalize_lang_code`, `turkish_language_name`).
  - Geriye dönük uyumlu `EnqueueMedia` JSON deserialization (`subtitles` alanı yokken `vec![]`).
  - `ResolvedCatalog::WithExternalSubtitles` ile `SingleSource` / `HlsMaster` seçenekleri (`ext_sub:0`, ...), `SubtitleSourcePlan::DirectUrl` üretimi, URL tekilleştirme ve `default_subtitle_lang` otomatik seçimi.
- **Sonra Kod:**
  - `crates/vela-core/src/bridge/subtitles.rs` (yeni modül)
  - `crates/vela-core/src/media_catalog_external.rs` (yeni modül)
  - Minimal bağlantılar: `protocol.rs`, `enqueue.rs`, `media_catalog.rs`, `bridge/mod.rs`, `lib.rs`

### Dilim 5.1-B — `vela-store` V6 Migration + `vela-bridge` Host + `vela-engine` / `vela-app` Bağlantısı
- **Önce Test:**
  - `crates/vela-store/tests/store_v6_tests.rs`: v5→v6 migration, `subtitles_json` yaz/oku, eski satırların `'[]'` varsayılanı.
  - `crates/vela-bridge/tests/bridge_host_tests.rs`: doğrulanmış `subtitles` dizisinin `bridge_inbox.subtitles_json` alanına yazılması ve geçersiz öğelerin sınırda reddi/elenmesi.
  - `crates/vela-engine/tests/bridge_resolver_tests.rs`: harici `.vtt` taşıyan tekil HLS medya playlist'inin `available_subtitles` ve `SubtitleSourcePlan::DirectUrl` üretmesi + uçtan uca yerel mock HTTP sunucu ile indirip `ffmpeg` mux doğrulaması.
  - `crates/vela-app/tests/phase4_bridge_tests.rs`: `bridge_inbox.subtitles_json` → `ResolvedEntry` aktarım doğrulaması.
- **Sonra Kod:**
  - `crates/vela-store/src/schema.rs` (V6), `crates/vela-store/src/bridge_inbox.rs`
  - `crates/vela-bridge/src/handler.rs`
  - `crates/vela-engine/src/bridge_resolver.rs`, `crates/vela-engine/src/catalog_resolver.rs`
  - `crates/vela-app/src/bridge.rs`

### Dilim 5.1-C — Chrome MV3 Eklentisi (`extension/subtitles.js` + Kancalar)
- **Önce Test:** `extension/tests/subtitles.test.js`
  - `.vtt`/`.srt` medya aday listesine (`st.items`) girmez, ayrı `st.subtitles` havuzuna girer.
  - `X-TIMESTAMP-MAP=` başlığı ve `seg_001.vtt` sayısal HLS segment kalıpları reddedilir.
  - `<track kind="subtitles|captions">` DOM öğeleri ile `fetch`/`XHR` `WEBVTT`/`.vtt`/`.srt` yanıtları yakalanır.
  - `clearFrameCandidates`, `pagehide` ve `clearTab` eski iframe altyazılarını temizler.
  - Hassas alan adları (`velaIsSensitiveUrl`) reddedilir.
  - Frame öncelikli eşleştirme (seçilen videonun frame'i + üst `frame_id = 0`) ve 24 öğe tavanı uygulanır.
- **Sonra Kod:**
  - `extension/subtitles.js` (yeni modül)
  - `extension/page-hook.js`, `extension/tab_items.js`, `extension/tab_state.js`, `extension/background.js`

### Faz 5.1 Bitti Tanımı (DoD) — Zorunlu 6 Kapı
1. `cargo fmt --check` → 0 fark.
2. `cargo clippy --workspace --all-targets -- -D warnings` → 0 uyarı.
3. `cargo test --workspace` → tüm testler geçer.
4. `node --test extension/tests/*.test.js` → tüm eklenti testleri geçer.
5. `npm.cmd --prefix ui run check` ve `npm.cmd --prefix ui run build` → 0 hata.
6. Release derleme + modül disiplini: `cargo build --release -p vela-bridge` ve `cargo build --release -p vela-app --features tauri/custom-protocol` hatasız tamamlanır; dosya boyutları `AGENTS.md` §2.4 yumuşak rehberine uygundur (yapay bölme ve `*_helpers`/`*_types` çöp çekmecesi yok).
- **DUR KAPISI 5.1:** Her dilim bitiminde test ve doğrulama çıktıları raporlanır; kullanıcı onayı olmadan bir sonraki dilime geçilmez.

## Güvenilir indirme · Dilim 1A — Dosyaları koruyarak teslim

- FFmpeg ve yt-dlp çıktılarını işe özel konumda doğrula. Teslim ve arşivde yeniden adlandırma sırasında mevcut dosyaları koru.
- Uzun Türkçe başlıklar, emoji, ayrılmış aygıt adları, sayaç ve altyazı eki için ad sınırlarını denetle.
- Aynı başlıklı 100 eşzamanlı çifti Linux ve Windows’ta ayrı ayrı sına. Her ortamda 200 gerçek dosya yolunu içerik ve iş kayıtlarıyla eşleştir. SRT ve VTT çakışmalarını, iptali ve teslim hatalarını da kapsa.
- Veritabanında teslim kaydı ve başlangıçta uzlaştırma 1B kapsamındadır.

## Güvenilir indirme · Dilim 1B — Kesinti sonrası teslim

- Doğrulanmış dosyayı taşımadan önce adayı kaydet. Çakışmada kaydı yeni adla güncelle. İş geçmişi, altyazı uyarısı ve teslim kaydı birlikte kesinleştikten sonra başarı bildir.
- Başlangıçta yalnızca ana süreç yarım teslimleri önce ele alır. Belirsiz dosyalar korunur. İnceleme isteyen iş kendiliğinden tekrar başlamaz.
- Doğrulamadan önce, kayıtla taşıma arasında, taşımadan sonra, değiştirilmiş hedefte ve son kayıtla bildirim arasında kesinti oluştur. Her durumda iki açılış ve tek iş kontrolü yap. Yazım hatasında başarı veya %100 olayı çıkmadığını denetle.

## Güvenilir indirme · Dilim 2A — Yayının tamamını kapsayan indirme planı

- Açık HLS listesinin 2, 3 ve 4 parçalı anlık görüntülerini durdur. Bitiş etiketi eklenen 5 parçalı EVENT, sabit VOD ve tek dönemli statik DASH ile indirmeyi doğrula.
- Seçilen video veya ses listesi açıksa iki akışın da parça istekleri başlamasın. Ana seçenek listesine bitiş koşulu uygulama.
- İki dönemli 8 saniyelik DASH için 4 saniyelik bir plan oluşturma. Dinamik yayınları ve birden fazla dönemi kullanıcıya anlaşılır biçimde bildir.
- Eklentiden gelen gömülü listelerde de aynı kurallar geçerli. Desteklenmeyen bir liste gönderildiğinde gelen kutusuna yazma ve uygulamayı uyandırma.
- Parça içeriği, son dosya doğrulaması ve eski parça kayıtlarının yeniden denetlenmesi sonraki dilimlere ait.

## Güvenilir indirme · Dilim 2B — İndirilen veriyi birleştirmeden önce sınama

- Sağlam 239.512 baytlık TS geçer. Aynı boyutta sıfırlanmış gövde, bozuk paket dizisi ve HTML yanıtı tamamlanmış parça sayılmaz. Geçici hatada yalnızca ilgili parça yeniden istenir.
- Parçalı MP4 başlangıç ve medya verileri rollerine göre kontrol edilir. Eksik başlangıç veya yarıda kesilmiş kutu birleştirmeye ulaşmaz.
- Doğrudan MP4 ve hazır dosyada başlık ile gerçek uzunluğu karşılaştır. Bitişi belirsiz medya verisinde FFprobe ile paketleri say. Sağlam, sessiz ve ayrı sesli örnekleri koru.
- Son dosya süre toleransları ve daha önce tamamlanmış parçalara içerik özeti ekleme ayrı dilimlerdir.

## Güvenilir indirme · Dilim 2C — Çıktı doğrulama

- `verify_media_fast` iki rotadan da seçilen profili, beklenen kapsayıcıyı, beklenen izleri, kısa klipler dâhil güvenilir süreyi ve kaynak zaman çizelgesini (`SourceTimeline`) alır.
- 10 sn beklenirken 3,904 ve 4,032 sn reddedilir; sağlam 10,027 sn tek hızlı incelemeyle `< 1 sn` içinde geçer.
- Ortası eksik 240 kare örneği şüpheli paket zaman damgası kontrolüyle yakalanır; gerçek VFR, kasıtlı `#EXT-X-DISCONTINUITY`, tek başına ses, fMP4 ve sessiz kaynaklar geçer.
- Yanlış kapsayıcı ve kayıp zorunlu ses reddedilir; yedek rota aynı teslim denetiminden geçer.

## Güvenilir indirme · Dilim 3 — Güvenilir duraklatma ve devam

- Akış parçaları, başlangıç dosyaları ve HTTP Range blokları için yazım anında SHA-256 özeti üretilir; uzunluk, özet ve `done` birlikte kaydedilir (`v8`).
- Parça süreleri, süreksizlik bayrakları, başlangıç parçası özeti ve listenin bitiş bilgisi devamda eksiksiz yeniden kurulur.
- `checkpoint` ve `recovery` ortak doğrulamayı kullanır: sağlam 5 parça tekrar indirilmez; aynı boyda sıfırlanan, kısaltılan, silinen veya değiştirilen yalnızca ilgili parça/başlangıç dosyası tekrar alınır; eski v6/v7 özetsiz kayıtlar önce medya doğrulamasıyla sınanır.

## Güvenilir indirme · Dilim 4 (4A/4B/4C) — Eklentiden işe kadar güvenilir kuyruk

- **4A:** Eklenti her gönderme eyleminde `request_id` üretir ve yanıt kaybında/yeniden başlatmada aynı kimliği korur; köprü aynı kimlik ve içerikte aynı sonucu döndürür, farklı içerikte reddeder; eski istemciler uyumlu kalır.
- **4B:** Gelen kutusu kiralı (`claim_token`, `claim_expires_at`) alınır; ağ çözümlemesi SQLite dışında çalışır ve uzun çözümlemeler kirayı yeniler; iş oluşturma ve gelen kutusunu kapatma tek işlemde yapılır (`v9`, `jobs.bridge_inbox_id` benzersiz); ilk parça öncesi geçici bağlam kaybolduysa sonsuz deneme yerine yeniden yakalama uyarısı verilir.
- **4C:** Önizleme aynı kayıt kimliğiyle kalıcı tutulur, açılışta bir kez gösterilir ve kullanıcı kararı olmadan indirmeye dönüşmez; geçici sırlar ve gömülü manifestler tüketimde/süre aşımında temizlenir; açık uygulamada periyodik temizlik çalışır ve günlüklerde URL sorgusu veya gizli başlık bırakılmaz.

### Dilim 5 — Köprü Protokol Hataları ve Sürüm Kabulü

- `vela-bridge` tam okunmuş çerçevelerde geçersiz JSON (`invalid_json`), bilinmeyen işlem (`unknown_op`) ve eksik alanlı istek (`invalid_request`) için döngüyü çökertmeden tipli hata yanıtı döndürür; ardından gelen `ping` aynı süreçte yanıtlanır.
- Eksik uzunluk, eksik gövde, sıfır uzunluk ve boyut sınırını aşan çerçevelerde süreç güvenli biçimde kapanır.
- Çalışma alanı biçim/clippy/test, eklenti ve arayüz kontrolleri, release ikilileri (`vela-app --features tauri/custom-protocol`, `vela-bridge`) ve gerçek Chrome MV3 gönderim kabulü doğrulanır.
