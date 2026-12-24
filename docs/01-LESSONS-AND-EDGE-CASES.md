# 01 — Eski Sistemden Kurtarılan Dersler ve Gerçek Dünya Uç Durumları

> Bu belge, eski **StreamVault v3.5.1** kod tabanının uçtan uca incelenmesinden çıkarılan kurumsal hafızayı korur. Kod çöpe atılabilir; ancak bu dosyadaki gerçek dünya dersleri **asla çöpe atılmaz**.

---

## 1. Kronik Sorunun Kök Nedenleri: "Başta Hızlı → Sonra Yavaş → Ses Takılarak İniyor"

Eski sistemde yaşanan bu kronik problem tek bir hatadan değil, **birbirini besleyen 6 yapısal hatadan** doğuyordu:

### 1.1. CDN'ler Bant Genişliğine (MB/s) Değil, RPS'ye (İstek/Saniye) Limit Koyar
- **Görüntü aşamasında:** HLS/DASH video segmentleri ortalama **1.5–4 MB** boyutundadır. 4–8 paralel bağlantıyla 10 MB/s indirilirken sunucuya saniyede yalnızca **3–6 istek (RPS)** gider → hız mükemmeldir.
- **Ses aşamasına geçildiğinde:** Ses segmentleri yalnızca **40–130 KB** boyutundadır. Aynı 4–12 paralel bağlantı bir anda **saniyede 50–150 istek** üretir!
- CDN (Cloudflare, Nginx `limit_req`, BunnyCDN vb.) bu RPS sıçramasını anında **HTTP 429** veya TCP reset (`WinError 10054`) ile cezalandırır.
- Eski regülatör bunu görünce soğuma + yüksek aralık uygular; ardından hızlı iyileşme çarpanı (`0.60`/`0.45`) aralığı düşünce yeniden RPS patlar → **testere dişi (2 sn akıp 20 sn donma)** döngüsü oluşur.

### 1.2. `regulator.py` İçindeki Kritik Sayaç Sıfırlama Hatası (AIMD Kilidi)
- Eski `HostHizRegulatoru._basari_isle` içinde aralık düşürme bloğu (`seri >= 3` veya `4` olunca `self._temiz_seri[host] = 0; seri = 0`) ile paralel parça artırma bloğu (`if seri >= 10`) **aynı `_temiz_seri` sayacını** kullanıyordu.
- Sonuç: Aralık varken `seri` her 3–4 istekte sıfırlandığı için `seri >= 10` koşulu aralık tamamen yok olana kadar **hiçbir zaman** tetiklenemiyordu. Paralel parça sayısı `1`'de kilitleniyordu.

### 1.3. Host-Bazlı Segment Boyutu EMA Zehirlenmesi (`_ort_segment`)
- `_ort_segment[host]` değeri `0.8 * eski + 0.2 * yeni` ağırlığıyla **tüm host için tekil** tutuluyordu.
- Video akışı bittiğinde aynı host için ortalama segment boyutu **~2.5 MB** kalıyordu. Ardından ses başladığında her 80 KB'lık ses segmenti, ortalama 1 MB'ın altına düşene kadar onlarca parça boyunca **"video segmentiymiş gibi" 3–8 saniyelik tam aralık cezası** yiyordu (`~15–30 KB/s`).

### 1.4. Tekil İstek Serileştirme + VBR Sahnelerde Sahte Yavaşlama Cezası
- `_aralik > 0` olduğunda tüm worker thread'leri tek bir `_son_istek[host]` zaman damgasında sıraya diziliyordu (paralellik fiilen 1'e düşüyordu).
- VBR videolarda karanlık/sakin sahnelerde segment boyutu düşünce MB/s düşer; eski kod `guncel_hiz < onceki * 0.85` görüp bunu sunucu yavaşlaması sanıyor, hedef parçayı düşürüp `doygun = 1.0` ile **40 istek boyunca** tavan artışını donduruyordu.

### 1.5. `yt-dlp` `FragmentFD` Head-of-Line Blocking ve HTTP/1.1 Maliyeti
- `yt-dlp`, parçaları HTTP/1.1 ve Python thread havuzuyla çekip tek `.part` dosyasına sıralı yazar. Fragment #100 429 yiyip beklerse #101–#111 tamamlanmış olsa bile ilerleme donar.
- Video ve ses sırayla (önce tüm video, sonra tüm ses) indirildiğinde, uzun videolarda video bitene kadar ses segmentlerinin imzalı URL token'larının (`expires=...`) süresi dolabiliyordu.
- İlerleme çubuğu video sonunda `%99.5`'e çıkıp ses aşamasına geçince `%85.0`'a **geri zıplıyordu**.

### 1.6. İndirme Sonu Bütünlük Taraması Donması
- `butunluk.py` içindeki `ffprobe -show_entries packet=pts_time` komutu videodaki yüz binlerce paketi tek tek okuyup Python'da sıralıyordu. 2 saatlik bir videoda bu işlem **%99.8 Doğrulanıyor** aşamasında **20–90 saniye** kilitlenmeye neden oluyordu.

---

## 2. Bir Daha Asla Tekrarlanmayacak Mimari Anti-Pattern'ler

1. **3.508 Satırlık Tanrı Dosyası (`indirici.py`):** Manifest parser, XML dönüştürücü, cookie yazıcı, geçici HTTP sunucu, SSE broker, görev kuyruğu, yt-dlp, FFmpeg ve bütünlük kontrolü aynı dosyadaydı.
2. **Global Monkey-Patching:** `ytdlp_utils.Popen.__init__` yamalanması, `ydl.urlopen`'un 3 kat iç içe sarmalanması ve `sys.meta_path` + `zipimport` ile çalışma anı sıcak güncelleme çok kırılgandır.
3. **`PyInstaller --onefile` + `pywebview` (WinForms/CLR) + Ham Win32 `ctypes`:** Her açılışta `%TEMP%`'e dosya açma gecikmesi, antivirüs yanlış pozitifleri, tek örnek/pencere odaklama/Job Object için 330 satır ham `ctypes` kodu.
4. **Sabit Localhost HTTP Köprüsü (`127.0.0.1:47891`) + Manuel Eşleştirme Anahtarı:** Kullanıcıya 32 haneli anahtar kopyalatma sürtünmesi ve sadece localhost HTTP sunucusunu CSRF/DNS Rebinding/brute-force'tan korumak için yazılan ~400 satır savunma kodu.
5. **Çift Dilde Mantık ve Stil Kopyası:** M3U8/MPD analizi ve dosya adı temizleme hem JS'de (`komut.js`) hem Python'da (`indirici.py`, `ayarlar.py`) iki kez yazılmıştı; CSS ortak blokları elle kopyalanıyordu.
6. **Altyazı İçin Çift Disk Yazımı:** 4 GB'lık video+ses birleştirildikten sonra altyazı gömmek için ikinci kez tüm dosya okunup yeniden mux'lanıyordu.
7. **Açılış Renk Patlaması (Flash) & Titreyen Sayılar:** Native pencere arka planı (`#0f172a`) ile CSS teması (`#121418`/`#f4f5f7`) uyuşmuyordu; `tabular-nums` olmadığı için hız ve yüzde rakamları sürekli sağa sola titriyordu.

---

## 3. Vela'da Mutlaka Korunması Gereken Gerçek Dünya Uç Durumları

Aşağıdaki kurallar eski projede kanla/tecrübeyle öğrenilmiştir; yeni mimaride **ilk günden tasarım sözleşmesine** gömülür:

### 3.1. Medya & Akış Uç Durumları
- **CODECS Eksik HLS Manifestleri:** Bazı sunucular `#EXT-X-STREAM-INF` satırında `AUDIO="audio0"` verip RFC 8216'nın zorunlu tuttuğu `CODECS="..."` özniteliğini yazmaz. Bu durumda video akışı sesli sanılıp ayrı ses akışıyla birleştirme atlanır ve dosya sessiz iner. Aynı master manifest içinde ayrı `TYPE=AUDIO` grubu varsa video akışı mutlaka sesli akışla eşleştirilmelidir.
- **MP4 Kodek Uyumluluk Tuzağı:** YouTube vb. sitelerde "en yüksek kalite" çoğu zaman `AV1`/`VP9` + `Opus` döner. Bunları doğrudan `.mp4` içine koymak Windows Media Player, iOS, WhatsApp ve kurgu programlarında açılmama/sessizlik yapar. `MP4 (Evrensel)` profili **H.264 (`avc1`) + AAC (`mp4a`)** öncelikli seçmeli; `AV1/VP9/Opus` isteyenler için `MKV (Orijinal)` sunulmalıdır.
- **Sahte Uzantılar & Bellek İçi Manifestler (Faz 4 için):** Bazı oynatıcılar M3U8/MPD içeriğini `.jpg`/`.txt` uzantısıyla veya `blob:` URL'si olarak üretir; göreli segment URL'leri mutlaka yakalanan `taban_url` (base URL) ile çözülmelidir.
- **HLS Süreksizliği (`#EXT-X-DISCONTINUITY`) ve VFR Videolar:** Reklam/ek parça geçişlerinde PTS zaman damgası sıfırlanabilir; ekran kaydı gibi VFR videolarda kare aralıkları düzensiz olabilir. Bütünlük kontrolü bunları hatalı bozuk dosya saymamalıdır.
- **MPEG-TS HLS Segmentlerinde `-f concat` PTS Boşluğu/A-V Kayması:** MPEG-TS HLS segmentlerinde FFmpeg `-f concat` demuxer PTS boşluğu/A-V kayması üretir; sürekli TS segmentler tek akışta birleştirilip `-fflags +genpts` ile mux'lanmalı ve `verifier` stream süre farkı + beklenen süre sapmasını doğrulamalıdır. Ham ADTS AAC copy sırasında MP4 için `-bsf:a aac_adtstoasc` yalnızca gerekli girdilere uygulanır; gerçek `#EXT-X-DISCONTINUITY` varsa yerel `local.m3u8` + FFmpeg native HLS demuxer kullanılır.
- **DRM Ön Tespiti:** `SAMPLE-AES`, Widevine/PlayReady/FairPlay UUID'leri, `skd://`, DASH `<ContentProtection>` veya tarayıcı EME `encrypted` olayı tespit edildiğinde indirme başlamadan kullanıcıya net "DRM Korumalı" uyarısı verilmelidir.
- **YouTube Tek-GET Hız Kısıtı ve `yt-dlp` JS Runtime Gereksinimi (Faz 1 Ölçüm Dersi):** YouTube (`googlevideo.com`), `Range` başlığı olmadan tek parça HTTP GET ile açılan akışları oynatma hızına (~0.7 MB/s video, ~15 KB/s ses) kısar; 10 MB `Range` (`HTTP 206`) parçalarıyla hız anında 5–150 kat artar (Faz 2'de çözülür). Ayrıca güncel `yt-dlp`, YouTube için JS runtime (`deno`/`node`/`bun`/`quickjs`) ister; `--no-warnings` ile uyarılar gizlenmemeli, sistemdeki mevcut JS runtime `--js-runtimes` ile açıkça verilmelidir.
- **Nginx `limit_conn` ve Düşük-RPS Sunucuları:** 429/503 tepkisi yalnızca `host_rps` değerini değil aynı hosttaki aktif akış kovalarının eşzamanlı bağlantı sınırını (`bucket.limit`) da `1`'e kadar düşürmelidir; `RateLimitExhausted` / geçici ağ hatası gibi kurtarılabilir indirme hatalarında `work_dir` ve SQLite segment checkpoint'i korunarak `Tekrar Dene` işleminin %0 tekrar indirmeyle devam etmesi sağlanır.

### 3.2. Güvenlik Değişmezleri
- **Manifest Güvenliği:** M3U8/MPD içindeki `file://`, `concat:`, `pipe:`, `fd:`, `ftp:`, `data:`, yerel Windows sürücü yolları (`C:\`, `\\server\...`) ve MPD XML içindeki `<!DOCTYPE` / `<!ENTITY` (XXE) tanımları ayrıştırıcı kapısında **reddedilmelidir**.
- **Çapraz-Origin Kimlik Sızıntısı Engeli:** `Authorization` başlığı yalnızca ana hedefle birebir aynı `(scheme, host, port)` origin'e gönderilir; HTTP 3xx yönlendirmelerinde ve farklı 3. parti CDN domain'lerine asla sızdırılmaz. `Cookie` başlığı alan adı, path, `Secure` (yalnızca HTTPS) ve son kullanma tarihine göre sıkı filtrelenir.
- **İkili Doğrulaması:** İndirilen `yt-dlp.exe` ve `ffmpeg.exe`/`ffprobe.exe` paketleri yalnızca katı TLS doğrulamalı (`https://`) resmi izinli domain'lerden indirilir ve çalıştırılmadan önce **SHA-256** (`constant-time` karşılaştırma) ile doğrulanır.

### 3.3. Windows Dosya Sistemi ve Süreç Hijyeni
- **Yasak Dosya Adları & Yol Sınırı:** `CON`, `PRN`, `AUX`, `NUL`, `COM1..9`, `LPT1..9` adları ön ekle kaçırılmalı; kontrol karakterleri ve `\/:*?"<>|` temizlenmeli; Windows 260 karakter yolu sınırı için dosya taban adı güvenli uzunlukta kırpılmalıdır.
- **Yasak İndirme Klasörleri:** Kök sürücü (`C:\`), UNC ağ yolları (`\\...`), Windows sistem dizinleri (`Windows`, `Program Files`, `Startup`) ve uygulamanın kendi veri klasörü (`%LOCALAPPDATA%\Vela`) reddedilmelidir.
- **Windows Antivirüs / Explorer Kilitleri:** Atomik dosya değiştirmelerde (`rename`/`replace`) kısa aralıklı yeniden deneme (backoff) uygulanmalıdır.
- **Yetim Alt Süreç Önlemi:** Uygulama çöktüğünde veya kapatıldığında açık kalan `ffmpeg.exe` / `yt-dlp.exe` süreçlerini temizlemek için **Windows Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`)** kullanılmalıdır; klasör/dosya açma (`explorer.exe`) ise Job Object'ten `CREATE_BREAKAWAY_FROM_JOB` ile ayrılmalıdır.

### 3.4. Chrome MV3 Eklenti Uç Durumları (Faz 4 Denetim Dersi)
- **Sahte DRM (Capability Probe) Yasağı:** `navigator.requestMediaKeySystemAccess` çağrısı tek başına DRM kanıtı değildir (YouTube ve modern oynatıcılar DRM'siz videolarda da tarayıcı yoklaması için çağırır); tarayıcı EME sinyali yalnızca gerçek medya `encrypted` olayından üretilir, manifest DRM tespiti `vela-core`'da yapılır.
- **Iframe (`frameId !== 0`) İzolasyonu ve `main_frame` Sıfırlaması:** `all_frames: true` ile gömülü oynatıcı iframe'inden gelen `vela_page_signal` (veya `tabs.onUpdated` `status: 'loading'` olayı) asla üst sekmenin `pageUrl`/`title` alanını ezmez ve `clearTab()` tetiklemez; sekme sıfırlaması yalnızca gerçek üst-seviye navigasyon/yenileme (`webRequest.onBeforeRequest` `types: ['main_frame']`) veya SPA üst-URL değişikliğinde (`#hash` hariç) yapılır.
- **MV3 Service Worker Uyku Dayanıklılığı:** Chrome MV3 `background.js` ~30 sn hareketsizlikte sonlanır; yakalanan sekme akışları ve DRM durumu yalnızca bellek içi `Map`'te değil `chrome.storage.session` üzerinde tutulur ve sekme kapanınca temizlenir.
- **SPA URL Geçiş Temizliği:** YouTube gibi SPA sitelerde yeni videoya geçerken `tabs.onUpdated` `status: "loading"` üretmeden `info.url` değiştirebilir; `info.url` mevcut `pageUrl`'den farklılaştığında sekmenin eski akışları ve DRM bayrağı sıfırlanır.
- **Mutlak URL Önceliği ve Kısıtlı `fetch` Okuması:** `page-hook` içinde göreli yolların düşmemesi için önce mutlak `resp.url` / `this.responseURL` kullanılır (yoksa `new URL(raw, location.href).href`); büyük binary/medya yanıtları (`video/`, `audio/`, `image/`, `font/`, `application/wasm`, `application/octet-stream` veya `content-length > MAX_LEN`) `.clone().text()` ile kopyalanmaz.
- **Çerçeve-Kapsamlı Aday Sahipliği ve Yakalanma Sırası:** Alt çerçeve (`sub_frame`) navigasyonu veya DOM'dan kaldırılan `<iframe>` için `pagehide` olayı yalnızca eşleşen `(frame_id[, document_id])` adaylarını temizler; üst sekmenin `pageUrl`/`title` bilgisini ve diğer çerçeveleri korur. Köprü aday sıralaması `kind_tier → capture_seq → score → url` anahtarını kullanır (URL'de dil heuristiği veya sabit bonus yasaktır) ve popup üzerindeki `source_hint` yalnızca host ile son ayırt edici yol segmentlerini gösterip query/token bilgisini gizler.

### 3.5. Gömülü Web Oynatıcılarında Harici (Sidecar) Altyazılar (Faz 5.1 Analiz Dersi)
- **Manifest Dışı Altyazı Gerçeği:** `7movies.mn` (`embed.vidrift.net`), Dizigom, Dizipal ve HDFilmcehennemi gibi sitelerde altyazılar HLS/DASH manifesti içinde (`#EXT-X-MEDIA:TYPE=SUBTITLES`) yer almaz; oynatıcı altyazıları ayrı `.vtt`/`.srt` istekleri veya HTML `<track>` DOM öğeleriyle yükler. Bu nedenle yalnızca manifest ayrıştırmak kullanıcıya "Altyazı yok" gösterir.
- **HLS Parçalı WebVTT Tuzağı:** `.vtt` uzantısı doğrudan medya adayı listesine (`st.items`) alınmamalıdır; çünkü bazı HLS yayınları yüzlerce `seg_001.vtt`, `seg_002.vtt` parçası üretir. Harici altyazılar ayrı bir havuzda tutulmalı ve HLS segment kalıpları (`X-TIMESTAMP-MAP=` başlığı veya ardışık sayısal segment URL kalıpları) kökünden elenmelidir.
- **Geç Yükleme (Lazy-Load) Gerçeği:** Bazı gömülü oynatıcılar kullanıcı CC menüsünden altyazıyı açana kadar `.vtt` ağ isteği atmaz. Bu nedenle eklenti hem DOM `<track>` gözlemini (`MutationObserver`) hem de ağ/`fetch`/`XHR` yakalamasını birlikte yürütmelidir.
