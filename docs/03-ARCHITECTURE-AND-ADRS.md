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

### ADR-007: Tarayıcı Köprüsü Harici (Sidecar) Altyazı Mimarisi (Faz 5.1)
- **Bağlam:** Vela v1.1.1 halihazırda `SubtitleSourcePlan::DirectUrl`, `subtitle_fetch.rs` (VTT/SRT/TTML → SRT) ve tek geçişli `ffmpeg` muxer altyapısına sahiptir. Ancak tarayıcı köprüsü harici (manifest dışı) altyazıları taşımadığı için `7movies.mn` (`embed.vidrift.net`) gibi oynatıcılarda yalnızca manifest içi altyazılar görünmekte, sidecar `.vtt`/`.srt` ve `<track>` öğeleri "Altyazı yok" olarak düşmektedir.
- **Reddedilen Alternatifler:**
  1. *Site-özel altyazı extractor/scraper yazmak:* `AGENTS.md` §2.7 kuralına aykırıdır ve kırılgandır.
  2. *`.vtt`/`.srt`'yi `VELA_NOISE_EXT_RE`'den çıkarıp `st.items` medya aday listesine karıştırmak:* HLS parçalı `.vtt` segment seli üretir, rozet sayısını ve popup video listesini kirletir.
  3. *Ham `.vtt` gövdelerini `EnqueueMedia` mesajına gömmek:* `MAX_NATIVE_MESSAGE_BYTES = 1 MiB` sınırını zorlar ve `SafeHttpUrl` sınır modelini deler.
- **Seçilen Mimari (Kök Neden Çözümü):**
  1. **Eklenti (`extension/subtitles.js` yeni modül + minimal kanca):**
     - `.vtt`/`.srt`, medya adayları için `VELA_NOISE_EXT_RE` içinde kalır (video listesi kirlenmez).
     - Sekme durumunda ayrı `st.subtitles` havuzu tutulur (`owners: [{ frame_id, document_id }]`, `url`, `lang`, `label`, `format`, `headers`, `source: 'track' | 'network'`, `capture_seq`).
     - İki kaynak dinlenir: (a) `page-hook.js` içinde `<track kind="subtitles|captions">` DOM taraması + `MutationObserver` ve `fetch`/`XHR` `WEBVTT`/`.vtt`/`.srt` yanıt kontrolü (`X-TIMESTAMP-MAP=` içeren HLS parçalı VTT'ler reddedilir); (b) `background.js` `webRequest` üzerinde `.vtt`/`.srt`/`text/vtt`/`application/x-subrip` yanıtlarının yakalanması (sayısal HLS segment kalıpları reddedilir).
     - `clearTab`, `clearFrameCandidates` (`sub_frame`/`pagehide`) ve `clearTabItems` hem `st.items` hem `st.subtitles` havuzunu birlikte temizler.
     - `popup_enqueue` sırasında seçilen videonun frame'ine ait altyazılar + üst frame (`frame_id = 0`) altyazıları önceliklendirilir; hassas siteler (`velaIsSensitiveUrl`) her noktada reddedilir.
  2. **Saf Çekirdek (`crates/vela-core/src/bridge/subtitles.rs` & `crates/vela-core/src/media_catalog_external.rs` yeni modüller — sıfır I/O):**
     - `BridgeSubtitleInput` (serde wire tipi) → `ValidatedBridgeSubtitle` (`SafeHttpUrl`, `sanitize_bridge_headers`, `is_sensitive_url` reddi, `normalize_lang_code`, ISO 639-2 + Türkçe etiket `turkish_language_name`, HLS segment URL filtresi, URL bazlı tekilleştirme ve sert tavanlar: en fazla 24 altyazı, URL `<= 4096` bayt, etiket `<= 120` karakter).
     - `BridgeRequest::EnqueueMedia` içine geriye dönük uyumlu `#[serde(default)] subtitles: Vec<BridgeSubtitleInput>` alanı eklenir.
     - `ResolvedCatalog::WithExternalSubtitles { inner: Box<ResolvedCatalog>, external_subtitles: Vec<ExternalSubtitleSource> }` dekoratör varyantı ile **tüm** katalog türlerine (`HlsMaster`, `DashManifest`, `SingleSource`, `Ytdlp`) tek noktadan harici altyazı eklenir (`ext_sub:0`, `ext_sub:1`, ... ID'leriyle). `build_resolved_media()` seçilen harici altyazıları mevcut `SubtitleSourcePlan::DirectUrl` tipine dönüştürür; böylece `subtitle_fetch`, `ffmpeg` muxer, `selection_json` (pause/resume) ve UI altyazı seçici sıfır yama ile doğal olarak çalışır.
  3. **Depolama (`vela-store` — V6 Migration):**
     - `bridge_inbox` tablosuna `subtitles_json TEXT NOT NULL DEFAULT '[]'` sütunu eklenir (`CURRENT_SCHEMA_VERSION = 6`).
  4. **Köprü ve Orkestrasyon (`vela-bridge`, `vela-engine`, `vela-app`):**
     - `vela-bridge` doğrulanmış altyazıları JSON olarak `bridge_inbox.subtitles_json` içine yazar.
     - `vela-app` (`bridge.rs`) ve `vela-engine` (`bridge_resolver.rs` + `catalog_resolver.rs`) `BridgeResolveInput.subtitles` üzerinden `ResolvedCatalog::with_external_subtitles()` çağırır.
- **Modül Boyutu & Korkuluk Uyumu:** Mevcut dosyaları gereksiz şişirmemek için yeni sorumluluk modülleri açılır; dosya boyutu `AGENTS.md` §2.4 ve `docs/05-GUARDRAILS.md` §1.1'deki yumuşak hedefi (`<= 450–500` satır) izler, mekanik satır limiti için yapay bölme veya `*_helpers` / `*_types` çöp çekmecesi açılmaz.
- **Bedel:** `Vela.exe`, `vela-bridge.exe` ve `extension/` birlikte güncellenmelidir; mevcut `vela.db` V6 migration ile geriye dönük uyumlu yükselir ve eski eklenti/mesajlar `#[serde(default)]` ile çalışmaya devam eder.

### ADR-008 — Doğrulamadan sonra dosya teslimi

- Aynı adı isteyen eşzamanlı işler, boşluk kontrolü ile taşıma arasındaki sürede birbirlerinin çıktısını değiştirebiliyor. En başta boş bir hedef oluşturmak da kullanıcıya doğrulanmamış bir dosya gösterir.
- Araçlar işe özel çalışma klasörüne yazar. `vela-engine`, hem hazır yt-dlp çıktısını hem FFmpeg çıktısını orada doğrular. Gerekirse başka diskteki girdiyi doğrulamadan önce hedef diskte işe özel geçici dosyaya kopyalar.
- Son adı belirleyen işlem `persist_noclobber` olur. Yalnızca ad çakışmasında bir sonraki aday denenir. Video ve harici altyazıların teslimi ayrı işlemlerdir. Altyazı sorunu doğrulanmış videoyu silmez ve arayüzde bildirilir.
- Ad sınırlarını `vela-core` belirler. Başarılı teslimin gerçek yolu iş kaydına gider. Dosya sistemi ile SQLite arasındaki kesintilerin uzlaştırılması ayrı bir çalışma gerektirir.

### ADR-009 — Teslimin kesintiden sonra sürdürülmesi

- Dosya taşıma ve SQLite kaydı ayrı işlemlerdir. SQLite kilidini taşıma boyunca tutmak, işlem geri alındığında diskteki dosyanın sahibini bulmayı sağlamaz. Teslim adayını taşıma öncesinde kalıcılaştırıyoruz.
- Yalnızca doğrulanmış çıktı için açık kayıt bulunur. Her ad değişikliği taşımadan önce yazılır. Dosya kimliği, boyut, değiştirme zamanı ve SHA-256 özeti bağlayıcıdır. Özet için teslimde sıralı bir okuma gerekir. Olağan açılışta arşiv taranmaz.
- Tek örnek seçildikten sonra birincil uygulama genel kurtarmadan önce açık kayıtları denetler. Doğrulanmış geçici dosya duruyorsa boş hedefe korumalı taşıma yapılır. Taşınmış dosya eşleşiyorsa aynı iş kapanır. Belirsiz dosya korunur ve kullanıcıya inceleme mesajı gösterilir.
- Altyazı sonucu belirsizse otomatik ikinci bir kopya üretilmez. Dosyalar korunur ve uyarı arşivde saklanır. Uygulama çökmesi ele alınır. Güç kesintisi ve donanım arızası için ek dayanıklılık garantisi verilmez.

### ADR-010 — Medya listesinin kapsamını indirmeden önce doğrulama

- Açık listede mevcut parçaların tamamını indirmek yayının tamamını garanti etmez. Yeni parçaları beklemek ise canlı kayıt desteği gerektirir. Vela bu durumda kullanıcıdan yayın tamamlanınca yeniden denemesini ister.
- HLS ana listesi yalnızca seçim sunar. Her medya listesi en az bir parça ve tek bir geçerli `#EXT-X-ENDLIST` satırı içermelidir. VOD etiketi tek başına aktarımın kesilmediğini göstermez. [RFC 8216 §6.2.1](https://www.rfc-editor.org/rfc/rfc8216.html#section-6.2.1) ve [§4.3.3.4](https://www.rfc-editor.org/rfc/rfc8216.html#section-4.3.3.4) temel alınır.
- DASH dönemleri farklı izler, başlangıç verileri ve zaman çizelgeleri içerebilir. Tüm dönemleri sırasıyla birleştirme desteği gelene kadar yalnızca tek dönemli sabit sunumlar planlanır. Koruma işaretleri her dönemde incelenir.
- Kararı `vela-core` verir. Köprü gömülü listede nedeni gösterir. Motor, seçilen akışların tümünü parça işçileri başlamadan denetler. Şema değişmez.

### ADR-011 — Parça kabulü ve şüpheli MP4 girdileri

- Motor aktarım uzunluğunu ham yanıtta, medya yapısını varsa şifre çözümünden sonra ve atomik yazımdan önce sınar. Parçanın yeniden istenmesini mevcut kuyruk yönetir. İçerik geçersizse aynı deneme bütçesinde en fazla bir tekrar yapılır. Başlangıç verisi tanımlanmamış fMP4 parçası yeniden istenmez. Kalıcı bozulma bütünlük hatasıdır.
- Çekirdek TS paket hizasını ve MP4 üst düzey kutu sınırlarını kontrol eder. Kapsayıcı ayrıştırma ve kodek işlemleri FFmpeg araçlarında kalır. Dosya uzantısı tek başına biçim kanıtı sayılmaz. [HLS §3](https://www.rfc-editor.org/rfc/rfc8216.html#section-3) ve [ISO BMFF başlangıç ve medya parçaları](https://www.w3.org/TR/mse-byte-stream-format-isobmff/) temel alınır.
- Doğrudan ve hazır dosyalarda kutu başlıkları okunur. Dosya sonunu aşan kutu kesin eksikliktir. Boyutu dosya sonuna bırakılan medya kutusunda, karar için tek bir FFprobe paket sayımı gerekir. Her parçaya ayrı süreç açılmaz.

### ADR-012 — Çıktı doğrulama ve şüpheli zaman çizelgesi kontrolü

- Hızlı doğrulayıcıya (`vela-tools::verifier`) hem yerel hem yedek rotadan seçilen format profili, beklenen kapsayıcı, beklenen video/ses izleri, güvenilir süre ve kaynak zaman çizelgesi (`has_discontinuity`, parça sayısı, en küçük parça süresi) aktarılır.
- Süre denetimi kısa klipleri atlamaz: `<= 15 sn` kliplerde `%10` (`0.5–1.5 sn`), daha uzun içeriklerde `%4` (en az `1.5 sn`) tolerans uygulanır; kapsayıcı ve ses/görüntü süre uyumu birlikte denetlenir.
- Gerçek sessiz kaynak ile zorunlu sesin kaybolması ayrılır: ses-yalnız profil, ayrı ses akışı veya seçili ses metaverisi varsa ses zorunludur; sessiz tekil kaynaklarda ses zorlanmaz.
- Sağlıklı çıktılar tek bir hızlı `ffprobe` çağrısıyla (`< 1 sn`) tamamlanır. Yalnızca kaynakta süreksizlik yokken `avg_frame_rate / r_frame_rate` sapması veya ses çerçeve açığı görülen şüpheli dosyalarda kare çözmeden paket `pts_time` boşluk denetimi yapılır ve süresi ayrı ölçülür; böylece gerçek VFR ve kasıtlı süreksizlik korunurken ortası eksik çıktılar teslimden önce engellenir.

### ADR-013 — Yazım anında SHA-256 özetli duraklatma ve kurtarma

- Akış parçaları (`segment_worker`), başlangıç dosyaları (`init.mp4`) ve HTTP Range blokları (`direct_range` / `direct_range_pool`) için diske yazılan son baytların (şifre çözme ve sahte başlık temizliği sonrası) SHA-256 özeti yazım sırasında tek geçişte hesaplanır.
- SQLite `v8` şemasında `segments` tablosu `sha256_hex`, `duration_secs` ve `discontinuity` sütunlarını taşır; `actual_bytes`, `sha256_hex` ve `state = 'done'` aynı işlemde yazılır. Başlangıç dosyasının uzunluk/özeti ile `target_duration_secs`, `media_sequence` ve `is_vod_ended` bilgileri `job_streams.headers_json` içinde saklanır.
- `checkpoint` ve `recovery` aynı ortak doğrulama fonksiyonunu (`verify_stored_artifact` / `verify_stored_init_file`) kullanır. Devam sırasında bir parça en fazla bir kez okunur; eksik veya özeti uyuşmayan dosya yalnızca kendi sırası için yeniden indirilir. Özeti `NULL` olan eski v6/v7 kayıtlarında mevcut yerel medya dosyası yapısal olarak doğrulanır.

### ADR-014 — İstek kimlikli, kiralı (lease) ve atomik tarayıcı kuyruğu ile kalıcı önizleme

- Eklenti her bilinçli gönderme eylemi için `request_id` üretir ve geçici iletim/servis çalışanı kesintilerinde `chrome.storage.session` üzerinden aynı `request_id` ile yeniden dener; iki bilinçli tıklama iki farklı `request_id` üretir.
- `vela-bridge` doğrulanan içeriğin kanonik SHA-256 özetini (`payload_hash`) hesaplayıp `bridge_inbox.request_id` benzersiz kısmi indeksi üzerinde tekil kayıt yazar: aynı `request_id` + aynı `payload_hash` önceki sonucu döndürür, farklı `payload_hash` `request_id_conflict` ile reddedilir. Eski `request_id`'siz istemciler `NULL` ile uyumlu kalır.
- `vela-app` kayıtları kısa SQLite `IMMEDIATE` işleminde `(claim_token, claim_expires_at)` kirasıyla alır; çözümleme ağ I/O'su işlem dışında yapılır ve kira periyodik yenilenir. Süresi dolmuş eski sahip işi kapatamaz.
- İndirme başlatma (`Download` veya kullanıcı onaylı `Preview`), `bridge_inbox` satırını kapatma, geçici başlık/manifest alanlarını temizleme ve `jobs(bridge_inbox_id)` benzersiz satırını yazma adımlarını tek SQLite işleminde birleştirir; görev yürütmesi yalnızca kalıcı commit sonrasında başlar.
- Önizleme kayıtları kullanıcı açıkça başlatana veya vazgeçene kadar `pending` kalır (açılışta bir kez gösterilir, sıfır iş oluşturur). Tüketilen satırların yalnızca asgari tekrar-tanıma metaverisi 24 saat tutulur; açık uygulamada periyodik temizlik çalışır ve tüm günlük kayıtları `redact_url_for_log` / `redact_urls_in_text` üzerinden sorgu/kimlik bilgisinden arındırılır.
