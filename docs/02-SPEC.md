# 02 — Ürün Sözleşmesi (Tek Doğruluk Kaynağı / SPEC)

## 1. Tek Cümlelik Öz
**Vela**, tarayıcıda veya doğrudan linkle erişilen DRM'siz video/ses akışlarını, kendini kanıtlamış araçların gücü (`yt-dlp`, `ffmpeg`) ve kararlı bir HTTP/2 segment aktarım çekirdeğiyle; hız düşmeden, ses takılmadan ve yarım kalmadan bilgisayara indiren native Windows masaüstü uygulamasıdır.

---

## 2. V1 Çekirdek Kapsamı ve Ölçülebilir Kabul Kriterleri

> **Öncelik:** Özellik sayısı değil, **çekirdek aktarım ve birleştirme kalitesidir.**

### Kriter 1 — Akıllı Çözümleme ve Akış Yönlendirme
- Kullanıcı bir URL yapıştırdığında (`http://` veya `https://`):
  - Doğrudan `.m3u8` / `.mpd` / `.mp4` / `.webm` akışıysa çekirdek motor doğrudan ayrıştırır.
  - Platform sayfasıysa (YouTube, Vimeo, X, Instagram, TikTok vb.) harici `yt-dlp.exe --dump-single-json` ile meta veri, kaliteler, ses dilleri ve akış URL'leri çıkarılır.
- DRM tespit edildiğinde indirme kuyruğa alınmaz, kullanıcıya net neden gösterilir.

- Vela’nın kendi motoru yalnızca tamamlandığı doğrulanan HLS medya listelerini ve tek dönemli statik DASH sunumlarını indirir. Seçilen ses ve video listelerinin ikisi de parçalar alınmadan önce denetlenir. Desteklenmeyen bir yayında kullanıcıya nedeni gösterilir.

### Kriter 2 — Hız Düşmeyen, Ses Takılmayan Aktarım Çekirdeği
- Video ve ses akışları **eşzamanlı ve bağımsız pacing** ile indirilir (uzun videoda ses token'ı bayatlamaz).
- **Ölçülebilir Başarı Testi (Faz 0 ve Faz 2 Kapısı):**
  - Yerel test sunucusunda aynı host üzerinde `12 req/s` sert hız sınırı altında `100 × 1.5 MB` VBR video segmenti + `100 × 80 KB` ses segmenti + rastgele bağlantı kopmaları ve `Retry-After` yanıtları ile test edildiğinde:
    1. **0 kalıcı takılma (stall)**: Hem video hem ses akışı testere dişi donma yaşamadan tamamlanır.
    2. **0 sessiz segment atlama**: Tüm 200 segment doğrulanmış bayt uzunluğuyla eksiksiz indirilir.
    3. **Monotonik ilerleme**: Raporlanan yüzde `0.0% → 100.0%` arasında **asla geri zıplamaz**.

### Kriter 3 — Çökme ve Duraklatma Dayanıklılığı (Segment Checkpoint)
- Yeni parçaların aktarım uzunluğu ve tanınan medya yapısı yazımdan önce denetlenir. Eksik medya başarı sayılmaz. Doğrudan veya hazır MP4 girdisinde kesin kesinti ve doğrulanamayan açık uçlu medya verisi teslimi durdurur.
- Akış parçaları, HTTP Range blokları ve başlangıç dosyaları için tüm dönüşümler tamamlandıktan sonra diske yazılan son baytların SHA-256 özeti yazım sırasında hesaplanır; uzunluk, özet ve `done` durumu birlikte SQLite'ta saklanır. Parça süresi, süreksizlik, başlangıç parçası ve listenin bitiş bilgisi de devam için korunur.
- Duraklatıp devam ettirildiğinde veya uygulama kapatılıp yeniden açıldığında devam ve kurtarma aynı doğrulamayı kullanır: sağlam parçaların %0'ı tekrar indirilir; eksik, değişmiş veya doğrulanamayan parçalar (ve eski özetsiz kayıtlarda medya doğrulamasından geçemeyenler) yalnızca etkilenen parça ve zorunlu bağımlılıklarıyla yeniden alınır.
- Head-of-Line blocking yoktur: Bir segment 429/timeout yerse yalnızca o segment geri çekilme kuyruğuna alınır, diğer segmentler inmeye devam eder.

### Kriter 4 — Tek Geçişli Birleştirme ve Hızlı Doğrulama
- Tüm akışlar indiğinde `ffmpeg.exe` ile **tek geçişte** işe özel geçici dosyaya birleştirilir (`-c copy` veya `ses` profilinde ses dönüşümü).
- Final doğrulama (`ffprobe.exe`) hem yerel hem yedek rotada seçilen profili, hedef kapsayıcıyı, beklenen video/ses izlerini (zorunlu ses ile gerçek sessiz kaynağı ayırarak) ve kısa klipler dâhil güvenilir süre toleransını denetler (**sağlıklı çıktıda < 1 saniye**).
- Kaynakta süreksizlik işareti yokken hızlı başlık incelemesi kare hızı veya ses çerçeve açığı nedeniyle şüpheli bir çıktıya işaret ederse, tüm kareleri çözmeden yalnızca paket zaman damgalarıyla beklenmeyen boşluk denetimi yapılır ve inceleme süresi ayrı kaydedilir.
- Doğrulanan dosya mevcut hedefin üzerine yazmadan teslim edilir. Ad doluysa sayaç eklenir. Harici altyazıların adında teslim edilen video adı kullanılır. Altyazı farklı bir ad aldıysa veya kaydedilemediyse kullanıcıya bildirilir.
- Yalnızca gerçek dosya yolu ve son durum birlikte kaydedildikten sonra %100 ve başarı bildirimi gönderilir. Temizlik bu kaydı izler. Kesinti sonrası aynı teslim ikinci bir indirme başlatmadan sonuçlandırılır. Dosyanın aidiyeti doğrulanamazsa kullanıcıdan klasörü incelemesi istenir.

### Kriter 5 — Format Profilleri
- `MP4 (Evrensel)`: H.264 (`avc1`) + AAC (`mp4a`) öncelikli seçim — tüm cihazlarda/oynatıcılarda sorunsuz açılır.
- `MKV (Kayıpsız / Orijinal)`: En yüksek ham kalite (`AV1`/`VP9`/`HEVC` + `Opus`/çoklu ses) — sıfır kalite kaybı.
- `Ses`: En iyi ses (`M4A` kopyalama veya `MP3` dönüşümü).

### Kriter 6 — Otomatik Araç Yönetimi
- İlk çalıştırmada `%LOCALAPPDATA%\Vela\bin\` altında `yt-dlp.exe`, `ffmpeg.exe`, `ffprobe.exe` yoksa kullanıcıya ilerleme gösterilerek resmi kaynaklardan katı TLS + **SHA-256** doğrulamasıyla kurulur.
- `yt-dlp.exe` güncellemesi arayüzden tek tıkla (`yt-dlp.exe -U`) yapılır.

### Kriter 7 — Kayıpsız, Tekrarsız Tarayıcı Kuyruğu ve Gizlilik
- Eklenti her bilinçli gönderme eylemi için benzersiz bir `request_id` üretir; yanıt kaybı veya yeniden iletimde aynı kimliği korur. Köprü aynı kimlik ve içerik için aynı sonucu döndürür, farklı içerikle kimlik tekrarını reddeder.
- Uygulama gelen kutusundan kayıtları kısa SQLite işlemiyle kiralı (`claim_token`, `claim_expires_at`) olarak alır; ağ çözümlemesi işlem dışında yapılır, uzun çözümlemelerde kira yenilenir. İş oluşturma ve gelen kutusunu kapatma tek atomik işlemde gerçekleşir; `jobs.bridge_inbox_id` benzersizdir.
- Önizleme kayıtları kullanıcı açıkça "İndir" veya "Kaldır" diyene kadar kalıcı kalır ve yeniden açılışta bir kez gösterilir; geçici yetki başlıkları ve gömülü manifestler tüketimde/süre aşımında temizlenir, günlüklerde URL sorgusu veya gizli bilgi bırakılmaz.

---

## 3. Kapsam Dışı Sınırlar (NON-GOALS)

İkinci Sistem Etkisi'ni (*Second-System Effect*) önlemek için sınırlar iki grupta tutulur:

### Kalıcı NON-GOALS (Tüm Sürümler)
- ❌ **DRM kırma / atlatma (Widevine/FairPlay/PlayReady).**
- ❌ **Rust içinde özel site extractor'ı (YouTube/Instagram parser) yazmak.**
- ❌ **Uygulama içine Python runtime gömmek veya yerel HTTP köprü sunucusu açmak.**
- ❌ **Zamanlanmış indirmeler, bulut senkronizasyonu, video kırpma/dönüştürme editörü.**

### V1 Sonrası Tamamlananlar / İleri Faz
- ✅ **Chrome MV3 eklentisi & Native Messaging (`vela-bridge`)** → **Faz 4** ile tamamlandı.
- ✅ **Harici (sidecar) altyazı yakalama ve tek geçişli gömme** → **Faz 5 / 5.1 (`v1.2.0`)** ile tamamlandı.
- ⏳ **Canlı yayın kaydı ve isteğe bağlı toplu playlist seçici** → Gelecek faz/kapsam dışı adayları olarak korunur.

---

## 4. Görsel Tasarım ve UX Sözleşmesi (Svelte 5 + TypeScript)

### 4.1. Tasarım Dili: "Obsidian Studio"
Gereksiz parıltıdan uzak, sakin, yüksek kontrastlı bir medya stüdyosu estetiği (Linear / IINA / Raycast çizgisinde).

**Varsayılan Koyu Tema — *Obsidian Studio***
| Token | Hex / Değer | Kullanım |
|---|---|---|
| `--bg-canvas` | `#0B0D12` | Ana pencere zemini (Tauri native pencere arka planı ile **birebir aynı** → 0 açılış parlaması) |
| `--bg-sidebar` | `#11141C` | Sol kenar çubuğu ve üst arama alanı |
| `--bg-card` | `#171B26` | Medya ve indirme kartları |
| `--bg-card-hover` | `#1D2231` | Kart üzerine gelme durumu |
| `--border-subtle` | `rgba(255, 255, 255, 0.07)` | İnce yüzey ayrımları |
| `--text-primary` | `#F1F5F9` | Başlıklar ve ana değerler |
| `--text-secondary` | `#94A3B8` | İkincil açıklamalar |
| `--text-muted` | `#64748B` | Teknik olmayan yan bilgiler |
| `--accent` | `#5B7CFA` (hover `#4C6EF5`) | Ana eylem butonları ("İndir", aktif sekme) |
| `--progress-gradient` | `linear-gradient(90deg, #4F7CFF, #22D3EE)` | Yalnızca aktif indirme çubuğu |
| `--state-success` | `#22C55E` | Tamamlandı, araçlar hazır |
| `--state-warning` | `#F59E0B` | Duraklatıldı, hız kısıtı / nefes alma |
| `--state-danger` | `#F43F5E` | Hata, DRM korumalı, Canlı rozeti |
| `--state-process` | `#A855F7` | Birleştiriliyor / Doğrulanıyor |

**Açık Tema — *Paper Studio***
- `--bg-canvas`: `#F8FAFC` · `--bg-sidebar`: `#F1F5F9` · `--bg-card`: `#FFFFFF` · `--border-subtle`: `#E2E8F0` · `--text-primary`: `#0F172A` · `--accent`: `#4361EE`.

### 4.2. Tipografi ve Sayısal Kararlılık
- Başlıklar: `"Segoe UI Variable Display", "Segoe UI", system-ui, sans-serif`
- Gövde: `"Segoe UI Variable Text", "Segoe UI", system-ui, sans-serif`
- Teknik / Monospace: `"Cascadia Mono", Consolas, monospace`
- **Zorunlu kural:** Tüm hız (`14.2 MB/s`), yüzde (`%68.4`), boyut (`312 / 840 MB`) ve kalan süre (`01:14`) alanlarında `font-variant-numeric: tabular-nums;` uygulanır.

### 4.3. Ekran Yerleşimi ve Kullanıcı Akışı
1. **Sol Kenar Çubuğu (200px):**
   - `Hazır / Çözümlenenler` · `İndirmeler` (canlı rozet) · `Arşiv` (arama + filtre)
   - Alt bölüm: Canlı toplam hız göstergesi, araç durumu (`yt-dlp / FFmpeg`), Ayarlar butonu.
2. **Üst Omnibar:**
   - URL yapıştır → otomatik çözümleme önizlemesi veya `Enter` ile hemen ekleme.
3. **Medya Kartı:**
   - Solda **16:9 küçük resim** (`96×54px`, köşede süre rozeti).
   - Başlığa tıklayınca satır içi (inline) dosya adı düzenleme.
   - Ana yüzeyde sadece sade bilgiler: `Kalite · Format · Boyut · Hız · Kalan Süre`.
   - Teknik ayrıntılar (segment sayısı `142/320`, 429 sayacı, akış türü) karta tıklayınca açılan **Detay Çekmecesi**nde tutulur.
4. **Sadeleştirilmiş Ayarlar:**
   - `0..16` parça sayısı seçicisi yerine 3 anlaşılır **Hız Profili**: `Akıllı (Önerilen)` · `Hızlı` · `Nazik (Sıkı Siteler)` + isteğe bağlı **Genel Hız Limiti** (`Sınırsız / 2 / 5 / 10 MB/s`).
