# 04 — Veri Modeli, Durum Makinesi ve Sınır Tipleri

> Prensip: *"Geçersiz durumları temsil edilemez yap"* (Yaron Minsky) ve *"Sınırda ayrıştır, içeride güven"* (*Parse, don't validate*).

---

## 1. SQLite Şeması (`vela.db`, WAL Modu, v1)

```sql
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS jobs (
    id              TEXT PRIMARY KEY,
    source_url      TEXT NOT NULL,
    title           TEXT NOT NULL,
    thumbnail_url   TEXT,
    output_dir      TEXT NOT NULL,
    output_path     TEXT,
    format_profile  TEXT NOT NULL CHECK (format_profile IN ('mp4_universal', 'mkv_original', 'audio_mp3', 'audio_m4a')),
    quality_target  TEXT NOT NULL, -- 'best' | '2160' | '1080' | '720' | '480' | '360'
    engine_kind     TEXT NOT NULL CHECK (engine_kind IN ('native_hls', 'native_dash', 'native_direct', 'ytdlp_fallback')),
    state           TEXT NOT NULL CHECK (state IN (
                        'queued', 'resolving', 'downloading', 'rate_limited',
                        'paused', 'muxing', 'verifying', 'completed', 'failed', 'cancelled'
                    )),
    total_bytes_est INTEGER NOT NULL DEFAULT 0,
    downloaded_bytes INTEGER NOT NULL DEFAULT 0,
    progress_pct    REAL NOT NULL DEFAULT 0.0 CHECK (progress_pct >= 0.0 AND progress_pct <= 100.0),
    duration_sec    REAL,
    error_code      TEXT,
    error_message   TEXT,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL,
    selection_json  TEXT           -- v5: kalıcı MediaSelection / altyazı / ses metadata / konteyner JSON
);

CREATE TABLE IF NOT EXISTS job_streams (
    id              TEXT PRIMARY KEY,
    job_id          TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    kind            TEXT NOT NULL CHECK (kind IN ('video', 'audio', 'subtitle')),
    stream_url      TEXT NOT NULL,
    headers_json    TEXT NOT NULL DEFAULT '{}',
    total_segments  INTEGER NOT NULL DEFAULT 0,
    done_segments   INTEGER NOT NULL DEFAULT 0,
    bytes_done      INTEGER NOT NULL DEFAULT 0,
    temp_dir        TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS segments (
    stream_id       TEXT NOT NULL REFERENCES job_streams(id) ON DELETE CASCADE,
    seq_index       INTEGER NOT NULL,
    url             TEXT NOT NULL,
    byte_range      TEXT,          -- 'start-end' veya NULL
    key_uri         TEXT,          -- HLS AES-128 anahtar URI
    iv_hex          TEXT,
    expected_bytes  INTEGER,
    actual_bytes    INTEGER NOT NULL DEFAULT 0,
    file_name       TEXT NOT NULL,
    state           TEXT NOT NULL CHECK (state IN ('pending', 'done', 'failed')),
    retries         INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (stream_id, seq_index)
);

CREATE INDEX IF NOT EXISTS idx_segments_pending ON segments(stream_id, state) WHERE state != 'done';
CREATE INDEX IF NOT EXISTS idx_jobs_state_created ON jobs(state, created_at DESC);

CREATE TABLE IF NOT EXISTS settings (
    key             TEXT PRIMARY KEY,
    value_json      TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS host_limits (
    host            TEXT NOT NULL,
    stream_kind     TEXT NOT NULL CHECK (stream_kind IN ('video', 'audio')),
    rps_limit       REAL NOT NULL,
    max_concurrent  INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL,
    PRIMARY KEY (host, stream_kind)
);
```

### 1.1. SQLite V6 Migration Sözleşmesi (`CURRENT_SCHEMA_VERSION = 6`)
Tarayıcı köprüsünden gelen harici (sidecar) altyazıları kalıcı ve geriye dönük uyumlu taşımak için `bridge_inbox` tablosu V6'da genişletilir:

```sql
ALTER TABLE bridge_inbox ADD COLUMN subtitles_json TEXT NOT NULL DEFAULT '[]';
```
- V5 ve öncesi satırlarda `subtitles_json` otomatik olarak `'[]'` değerini alır.
- `subtitles_json`, yalnızca `vela-core` sınırında doğrulanmış `BridgeSubtitleInput` / `ValidatedBridgeSubtitle` JSON dizisini saklar (ham `.vtt`/`.srt` gövdesi saklanmaz).

---

## 2. Resmi Durum Makinesi (`JobState` & `JobEvent`)

### 2.1. Rust Tip Sözleşmesi (`vela-core`)
Gevşek string alanlar ve çelişkili boolean bayraklar **yasaktır**. Durum yalnızca açık `enum` ile temsil edilir:

```rust
pub enum JobState {
    Queued,
    Resolving,
    Downloading,
    RateLimited { resume_at_ms: i64, retry_count: u32 },
    Paused,
    Muxing,
    Verifying,
    Completed { output_path: PathBuf, total_bytes: u64 },
    Failed { code: ErrorCode, user_message: String },
    Cancelled,
}

pub enum JobEvent {
    StartResolve,
    Resolved,
    BeginDownload,
    HitRateLimit { resume_at_ms: i64 },
    CooldownElapsed,
    PauseRequested,
    ResumeRequested,
    AllStreamsFetched,
    MuxCompleted,
    VerifyCompleted { output_path: PathBuf, total_bytes: u64 },
    Fail { code: ErrorCode, user_message: String },
    CancelRequested,
    RetryRequested,
}
```

### 2.2. Geçiş Matrisi (İzinli & Yasaklı Geçişler)

| Mevcut Durum | İzinli Olaylar → Hedef Durum | Kesin Yasak Örnekleri |
|---|---|---|
| `Queued` | `StartResolve → Resolving`, `BeginDownload → Downloading`, `PauseRequested → Paused`, `CancelRequested → Cancelled` | `Muxing`, `Completed` |
| `Resolving` | `Resolved → Downloading`, `Fail → Failed`, `PauseRequested → Paused`, `CancelRequested → Cancelled` | `Verifying`, `Completed` |
| `Downloading` | `HitRateLimit → RateLimited`, `AllStreamsFetched → Muxing`, `PauseRequested → Paused`, `CancelRequested → Cancelled`, `Fail → Failed` | `Resolving`, `Completed` (Mux + Verify atlanamaz!) |
| `RateLimited` | `CooldownElapsed / ResumeRequested → Downloading`, `PauseRequested → Paused`, `CancelRequested → Cancelled`, `Fail → Failed` | `Muxing`, `Completed` |
| `Paused` | `ResumeRequested → Queued`, `CancelRequested → Cancelled` | `Muxing`, `Completed` |
| `Muxing` | `MuxCompleted → Verifying`, `CancelRequested → Cancelled`, `Fail → Failed` | `Paused`, `Downloading` |
| `Verifying` | `VerifyCompleted → Completed`, `Fail → Failed`, `CancelRequested → Cancelled` | `Paused`, `RateLimited` |
| `Completed` | `RetryRequested → Queued` | `Downloading`, `Muxing`, `Paused` |
| `Failed` | `RetryRequested → Queued`, `CancelRequested → Cancelled` | `Muxing`, `Completed` |
| `Cancelled` | `RetryRequested → Queued` | `Downloading`, `Completed` |

**Değişmezler:**
1. Her durum geçişi yalnızca `vela-core::state::transition(current, event)` saf fonksiyonu üzerinden gerçekleşir; doğrudan `job.state = ...` ataması yapılmaz.
2. `Completed` durumuna **yalnızca** `Verifying` başarılı olduktan sonra geçilebilir.
3. Terminal veya duraklamış durumlarda (`Completed`, `Failed`, `Cancelled`, `Paused`) aktif ağ görevi ve hız sayacı her zaman sıfırdır.

---

## 3. Monotonik İlerleme ve Hız Hesaplama Sözleşmesi

Eski sistemde video %99.5'e çıkıp ses başlayınca %85.0'a düşme hatası şu kuralla kalıcı olarak çözülür:

1. **Ağırlıklı İlerleme (Segment Sayısı + Bilinen Bayt):**
   - İndirme aşaması genel ilerlemenin `%0.0 – %96.0` aralığını, `Muxing` `%96.0 – %99.0` aralığını, `Verifying` `%99.0 – %100.0` aralığını kaplar.
   - Hem Video hem Ses akışı varsa, toplam ilerleme iki akışın bileşkesidir:
     - `video_fraction = done_video_segments / total_video_segments`
     - `audio_fraction = done_audio_segments / total_audio_segments`
     - `transfer_fraction = 0.85 * video_fraction + 0.15 * audio_fraction` *(her iki akışın gerçek segment toplamı biliniyorsa tek toplam bayt/segment oranı da kullanılabilir; ama yeni akış sonradan eklenmeyeceği için çözümlemede ikisi de baştan bilinir).*
   - **Monotonik Kilit:** Görev belleğinde `max_reported_pct` tutulur; UI'a basılan yüzde `max(max_reported_pct, calculated_pct)` olarak verilir (`RetryRequested` hariç asla geri düşmez!).
2. **Hız Yumuşatma:** Anlık sıçramaları önlemek için 3 saniyelik kayan pencere (veya `0.35 * anlik + 0.65 * onceki` EMA) kullanılır; `tabular-nums` ile sabit genişlikte gösterilir.

---

## 4. Sınır Tipleri ("Parse, Don't Validate")

Dış dünyadan (kullanıcı, `yt-dlp`, manifest, dosya sistemi) gelen her veri yalnızca giriş sınırında doğrulanıp şu sarmalayıcı tiplere çevrilir:

- `SafeHttpUrl`: Yalnızca geçerli `http://` / `https://`, `\r\n\0` içermez, `host()` boştur olamaz.
- `SanitizedFilename`: Windows yasak karakterleri (`\/:*?"<>|`) ve kontrol karakterleri temizlenmiş, Windows aygıt adları (`CON`, `PRN`, `AUX`, `NUL`, `COM1..9`, `LPT1..9`) kaçırılmış, yol uzunluğu tavanına uygun temiz ad.
- `SafeDownloadDir`: Kök dizin (`C:\`), UNC yolu (`\\...`), Windows sistem dizini (`SystemRoot`, `ProgramFiles`, `Startup`) ve `%LOCALAPPDATA%\Vela` olmadığı doğrulanmış yazılabilir yerel klasör.
- `ValidatedManifest`: `file://`, `concat:`, `pipe:`, yerel sürücü yolları ve XML `DOCTYPE`/`ENTITY` içermediği doğrulanmış, göreli segment/key URI'leri `base_url` ile mutlak `SafeHttpUrl`'e çözümlenmiş M3U8/MPD modeli.
- `ScopedHeaders`: Her hedef `Origin (scheme, host, port)` için `Authorization` ve `Cookie` başlıklarını yalnızca izinli origin'e gönderen izole başlık taşıyıcısı (3xx yönlendirmesinde veya 3. parti CDN'de otomatik düşürülür).
- `ValidatedBridgeSubtitle` / `ExternalSubtitleSource`: Tarayıcı köprüsünden gelen harici (sidecar) altyazı kayıtları; yalnızca `SafeHttpUrl` (hassas alan adları ve HLS segment kalıpları reddedilir), `ScopedHeaders` uyumlu `sanitize_bridge_headers`, normalize edilmiş dil/ISO 639-2/etiket ve sert tavanlar (en fazla 24 öğe, URL `<= 4096` bayt, etiket `<= 120` karakter) ile doğrulanır.
