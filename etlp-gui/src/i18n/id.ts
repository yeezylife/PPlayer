import { zhCN } from "./zh-CN";

export const id: typeof zhCN = {
    ...zhCN,
    ov_addr_copy_failed: "Failed to copy local address",
    vp_filter_checking: "Checking…",
    ov_recent_sync: "Sinkronisasi Terbaru",
    ov_recent_sync_clear: "Hapus",
    ov_recent_sync_clear_failed: "Failed to clear recent sync history",
    ov_recent_sync_empty: "Tidak ada aktivitas sinkronisasi terbaru",
    ov_recent_sync_completed: "Sinkronisasi selesai",
    ov_recent_sync_backfill: "Pengisian riwayat",
    ov_recent_sync_already: "Sudah ditonton",
    ov_recent_sync_failed: "Kesalahan sinkronisasi",
    ov_recent_sync_open_mapping_tip: "Buka pemetaan ID Bangumi untuk menambahkan aturan",
    ov_recent_sync_search_bangumi: "Cari {target} di Bangumi",
    ov_recent_sync_open_link_tip: "Buka tautan",
    ov_recent_sync_multi_bgm: "{count} entri Bangumi",
    ov_recent_sync_movie: "Film",
    ov_recent_sync_backfill_eps: "Diisi ulang {range}",
    ov_recent_sync_plus_eps: "Diisi ulang {count} ep.",
    ov_recent_sync_plus_eps_one: "Diisi ulang {count} ep.",
    sys_notifications: "Notifikasi",
    sys_sync_notify_mode: "Notifikasi Hasil Sinkronisasi",
    sys_sync_notify_mode_desc:
        "Atur apakah notifikasi desktop ditampilkan untuk hasil sinkronisasi Bangumi / Trakt (digabung menjadi paling banyak satu popup per sesi)",
    sys_local_playback_history: "Riwayat Pemutaran Lokal",
    sys_local_playback_history_desc:
        "Simpan pemutaran selesai tanpa hasil sinkronisasi ke riwayat lokal",
    sys_sync_notify_off: "Mati",
    sys_sync_notify_failure_only: "Hanya Kegagalan",
    sys_sync_notify_all: "Semua Hasil",

    // App
    app_name: "Kiseki",

    // Common
    add: "Tambah",
    add_placeholder: "Ketik dan tekan Enter untuk menambahkan",
    open_dir: "Buka Folder",
    loading: "Memuat konfigurasi…",

    // Overview
    page_overview: "Ikhtisar",
    ov_service: "Layanan Lokal",
    ov_running: "Berjalan",
    ov_stopped: "Berhenti",
    ov_port: "Port",
    ov_port_desc: "Alamat pendengaran lokal",
    ov_uptime: "Waktu Aktif",
    ov_uptime_desc: "Sejak layanan dimulai",
    ov_address: "Alamat",
    ov_address_desc: "Hanya localhost",
    ov_config: "Konfigurasi",
    ov_config_file: "File Konfigurasi",
    ov_config_file_desc: "Lihat atau buka di editor eksternal",
    ov_edit_config: "Edit Konfigurasi",
    ov_restart: "Mulai Ulang Layanan",
    ov_restart_desc:
        "Hentikan layanan, bebaskan sumber daya, dan mulai ulang dengan konfigurasi terbaru",
    ov_about: "Tentang",
    ov_about_desc: "Informasi versi dan ucapan terima kasih open source",
    ov_view: "Lihat",
    ov_start: "Mulai",
    ov_stop: "Hentikan",

    // Toasts
    toast_started: "Layanan dimulai di port {port}",
    toast_stopped: "Layanan dihentikan",
    toast_restarted: "Layanan dimulai ulang di port {port}",
    toast_start_failed: "Gagal memulai layanan",
    toast_stop_failed: "Gagal menghentikan layanan",
    toast_restart_failed: "Gagal memulai ulang layanan",
    toast_open_failed: "Gagal membuka",
    sync_not_configured: "Belum dikonfigurasi — isi kolom terlebih dahulu",

    // Player
    page_player: "Pemutar",
    pl_type: "Jenis Pemutar",
    pl_type_desc: "Pilih pemutar media lokal",
    pl_startup: "Opsi Startup",
    pl_fullscreen: "Layar Penuh",
    pl_fullscreen_desc: "Buka pemutar dalam mode layar penuh",
    pl_mute: "Mulai Dalam Mode Senyap",
    pl_mute_desc: "Mulai dalam mode senyap (mpv --mute=yes)",
    pl_pretty_title: "Judul Cantik",
    pl_pretty_title_desc: "Tambahkan nama server di awal judul jendela pemutar",
    pl_kill_start: "Tutup Saat Startup",
    pl_kill_start_desc: "Tutup proses pemutar yang ada saat startup",
    pl_path: "Path Pemutar",
    pl_path_desc: "Opsional — biarkan kosong untuk menggunakan pemutar dari PATH sistem",
    pl_browse: "Telusuri…",
    pl_path_error: "Path tidak ditemukan — periksa input",
    pl_progress_support:
        "Pelaporan kemajuan: mpv / IINA didukung penuh — pembaruan real-time selama pemutaran, simpan posisi lanjut saat keluar, tandai sebagai ditonton, sinkronisasi dengan Trakt / Bangumi, dan pelacakan per episode. Pemutar lain hanya menyimpan posisi akhir dan menyinkronkan saat keluar, tanpa pelaporan real-time; VLC memutar seluruh musim secara berurutan, MPC dan dandanplay untuk satu episode, pembacaan posisi di PotPlayer hanya berfungsi di Windows",
    pl_playback: "Pemutaran & Penandaan",
    pl_completion_percent: "Ambang Selesai (%)",
    pl_completion_percent_desc:
        "Tandai sebagai sudah ditonton dan sinkronkan ke Bangumi / Trakt saat progres mencapai atau melewati persentase ini; di bawahnya, posisi disimpan untuk dilanjutkan (bawaan 90%, rentang 1–100).",
    pl_completion_percent_invalid: "Ambang selesai harus antara 1 dan 100",
    pl_resume_rewind_sec: "Mundur saat Melanjutkan (dtk)",
    pl_resume_rewind_sec_desc:
        "Detik yang dimundurkan saat menyimpan posisi lanjutan yang belum selesai; 0 menyimpan posisi berhenti yang tepat (bawaan 2, rentang 0–60).",
    pl_resume_rewind_sec_invalid: "Mundur saat melanjutkan harus antara 0 dan 60 detik",
    pl_chapters_priority: "Injeksi Bab Cloud (mpv)",
    pl_chapters_priority_desc:
        "Mengontrol cara penanda intro, kredit, dan bab Emby/Jellyfin diinjeksikan ke mpv: pertahankan bab tertanam dan injeksi hanya jika tidak ada (bawaan), selalu timpa dengan bab cloud, atau nonaktifkan.",
    pl_chapters_priority_fallback: "Tertanam Dulu (Cadangan)",
    pl_chapters_priority_override: "Cloud Dulu (Timpa)",
    pl_chapters_priority_off: "Nonaktif",

    // Version prefer
    page_vp: "Preferensi Versi",
    vp_priority: "Urutan Prioritas Versi",
    vp_keywords: "Label Versi",
    vp_keywords_desc:
        "Jika ada beberapa file untuk episode yang sama, file yang jalurnya cocok dengan label paling atas dalam daftar akan dipilih. Contoh: «TeamX → GroupA → StreamB» — jika ketiga versi tersedia, TeamX dipilih; jika tidak, GroupA; dan seterusnya",
    vp_keywords_placeholder: "mis. TeamX, GroupA, StreamB",
    vp_playlist: "Terapkan ke Playlist",
    vp_playlist_desc: "Gunakan preferensi versi saat membuat playlist",
    vp_subtitle: "Preferensi Subtitle",
    vp_sub_priority: "Prioritas Subtitle",
    vp_sub_priority_desc: "Cocokkan kata kunci track subtitle secara berurutan",
    vp_sub_priority_placeholder: "mis. Simplified, CHS",
    vp_sub_extract: "Ekstraksi Subtitle Antar Versi",
    vp_sub_extract_desc:
        "Ekstrak subtitle dari versi lain ketika tidak ditemukan di versi saat ini",
    vp_sub_extract_placeholder: "mis. CHS, Simplified",
    vp_limits: "Batas Playlist",
    vp_max_eps: "Maks. Episode Per Sesi",
    vp_max_eps_desc:
        "Episode dipotong ketika batas ini tercapai; 0 atau kosong berarti tidak terbatas (disarankan: 10–100)",
    vp_filter: "Sidik Jari Versi",
    vp_filter_desc:
        "Mengekstrak fitur versi dari jalur file yang sedang diputar sebagai «sidik jari». Hanya episode yang jalurnya cocok dengan set fitur yang persis sama yang ditambahkan ke daftar putar, mengunci seluruh musim ke versi yang sama. Contoh: jika regex cocok dengan «TeamX» dan «1080p» di file saat ini, hanya episode yang berisi kedua kata tersebut yang disertakan (kosong = nonaktif)",
    vp_filter_placeholder: "mis. |TeamX|1080p|CHS",
    vp_filter_valid: "Regex valid",
    vp_filter_invalid: "Regex tidak valid",

    // Network
    page_network: "Jaringan",
    net_proxy_http: "Proxy HTTP",
    net_proxy_https: "Proxy HTTPS",
    net_proxy_socks5: "Proxy SOCKS5",
    net_proxy_desc:
        "Isi host:port saja; tempel URL lengkap untuk deteksi skema otomatis; kosongkan untuk menonaktifkan",
    net_proxy_https_desc:
        "Digunakan untuk koneksi terenkripsi (HTTPS); jika kosong, beralih ke proxy HTTP; format sama seperti HTTP",
    net_proxy_socks5_desc:
        "Merutekan semua lalu lintas protokol; ideal untuk jaringan tanpa terowongan HTTP; biarkan kosong untuk menonaktifkan",
    net_proxy_enabled: "Aktifkan Proxy",
    net_proxy_enabled_desc:
        "Saat dinonaktifkan, URL disimpan tetapi semua koneksi langsung; IP privat (192.168.x, 10.x dll.) selalu melewati proxy secara otomatis",
    net_skip_tls: "Lewati Verifikasi TLS",
    net_skip_tls_desc:
        "Untuk server media dengan sertifikat yang ditandatangani sendiri — tidak aman",
    net_redirect: "Deteksi Pengalihan",
    net_redirect_hosts: "Host untuk Memeriksa Pengalihan",
    net_redirect_hosts_desc:
        "URL stream dari host ini diperiksa untuk pengalihan 30x sebelum dikirim ke pemutar (kosong secara default)",

    // System
    page_system: "Sistem",
    sys_appearance: "Tampilan",
    sys_theme: "Tema",
    sys_theme_desc: "Terang, gelap, atau sesuai sistem",
    sys_lang: "Bahasa",
    sys_lang_desc: "Bahasa antarmuka",
    sys_theme_system: "Sistem",
    sys_theme_light: "Terang",
    sys_theme_dark: "Gelap",
    sys_lang_system: "Sistem",
    sys_display: "Layar",
    sys_font_size: "Ukuran Font",
    sys_font_size_desc: "Sesuaikan ukuran teks antarmuka",
    sys_zoom: "Zoom Antarmuka",
    sys_zoom_desc: "Skala umum untuk HiDPI / resolusi tinggi — DPR saat ini: {dpr}",
    sys_font: "Font Antarmuka",
    sys_font_desc: "Pilih font antarmuka",
    sys_font_default: "Default (system-ui)",
    sys_startup: "Startup",
    sys_autostart: "Mulai Saat Login",
    sys_autostart_desc: "Jalankan aplikasi secara otomatis saat login sistem",
    sys_silent_start: "Startup Senyap",
    sys_silent_start_desc:
        "Mulai tersembunyi di tray hanya saat login otomatis; peluncuran manual tetap menampilkan jendela utama",
    sys_service: "Local Service",
    sys_listen_port: "Listen Port",
    sys_listen_port_desc:
        "Port used by the browser userscript to reach the local service. Changing it restarts the service automatically and must match the userscript port.",
    sys_listen_port_invalid: "Port must be between 1 and 65535; corrected automatically",
    sys_logs_title: "Log",
    sys_log_level: "Level Log",
    sys_log_level_desc: "Atur Debug untuk output yang lebih detail saat debugging",
    sys_log_max_size: "Ukuran Log Maks. (MB)",
    sys_log_max_size_desc:
        "Beralih ke file baru ketika file saat ini melebihi ukuran ini (20–200 MB)",
    sys_log_max_size_capped: "Dibatasi maksimum 200 MB",
    sys_log_max_size_floored: "Dinaikkan ke minimum 20 MB",
    sys_log_max_files: "Jumlah File Log Maks.",
    sys_log_max_files_desc:
        "Jumlah file log yang dirotasi untuk disimpan (1–14); yang terlama dihapus",
    sys_log_max_files_capped: "Dibatasi maksimum 14 file",
    sys_log_mask: "Sembunyikan Token Sensitif",
    sys_log_mask_desc: "Ganti teks sensitif dalam log dengan placeholder",
    sys_cache: "Cache",
    sys_cache_size: "Ukuran Cache Saat Ini",
    sys_cache_size_desc: "Ruang disk yang digunakan oleh log dan cache runtime lainnya",
    sys_cache_clear: "Bersihkan Cache",
    sys_cache_clear_desc: "Kosongkan file log untuk membebaskan ruang disk",
    cache_confirm_title: "Bersihkan Cache",
    cache_confirm_message:
        "Layanan harus dihentikan sebelum membersihkan cache, jika tidak log yang sedang ditulis bisa menjadi tidak konsisten. Apakah Anda mengonfirmasi bahwa layanan telah dihentikan dan ingin melanjutkan?",
    cache_confirm_ok: "Bersihkan",
    cache_confirm_cancel: "Batal",
    cache_stop_first: "Hentikan layanan sebelum membersihkan cache",
    cache_cleared: "Cache dibersihkan, membebaskan {size}",
    sys_general: "Umum",
    sys_about: "Tentang",
    sys_about_desc: "Informasi versi dan ucapan terima kasih open source",
    sys_download: "Unduhan",
    sys_speed_limit: "Batas Kecepatan (MiB/s)",
    sys_speed_limit_desc:
        "Membatasi bandwidth yang digunakan oleh unduhan dan pra-cache (MiB/s); 0 = tidak terbatas",
    sys_download_note:
        "Pra-cache dan mode unduhan dipicu oleh perintah skrip pengguna browser, bukan di sini: 'cache saat memutar' dalam skrip adalah pra-cache, dan 'unduh saja' adalah mode unduhan; mode unduhan juga memerlukan akun server media Anda mengizinkan pengunduhan aset",
    sys_trakt: "Scrobbling Trakt.tv",
    sys_trakt_sync_note:
        "Saat pemutaran selesai, tontonan Anda secara otomatis disinkronkan dengan Trakt: mencapai sekitar 80% atau lebih menandai episode sebagai ditonton, kurang dari itu tidak ditandai; episode lain dari musim yang sama yang telah Anda selesaikan di server media juga ditandai, tanpa menduplikasi yang sudah ada. Di bawah 80% posisi Anda disimpan untuk dilanjutkan nanti, dan episode berikutnya muncul di 'Lanjutkan Menonton'; memutar ulang episode yang sama mencatatnya lagi — apakah interval singkat diizinkan dikendalikan oleh toggle 'izinkan duplikat' di bawah.",
    sys_trakt_enabled: "Aktifkan Sinkronisasi Trakt",
    sys_trakt_enabled_desc:
        "Jika mati, tidak ada data tontonan yang disinkronkan ke Trakt",
    sys_trakt_setup_copy_failed: "Gagal menyalin — pilih dan salin secara manual",
    sys_trakt_id: "Client ID",
    sys_trakt_id_desc:
        "Opsional: biarkan kosong untuk memakai login bawaan Kiseki; isi hanya jika memakai aplikasi Trakt Anda sendiri",
    sys_trakt_id_placeholder: "Opsional: Client ID aplikasi Trakt Anda",
    sys_trakt_secret: "Client Secret",
    sys_trakt_secret_desc:
        "Opsional: hanya untuk aplikasi Trakt rahasia milik Anda; biarkan kosong untuk login kode perangkat tanpa kunci",
    sys_trakt_secret_placeholder: "Opsional: Client Secret aplikasi Anda",
    sys_trakt_host: "Aktifkan Host",
    sys_trakt_host_desc:
        "Kata kunci host yang dipisahkan koma, kosong untuk menonaktifkan；mis. emby.local, 192.168.1",
    sys_trakt_host_placeholder: "mis. localhost, 192.168., emby.example.com",
    sys_trakt_dup: "Izinkan Penandaan Ulang",
    sys_trakt_dup_desc:
        "Saat aktif, setiap penyelesaian menandai ulang episode/film yang sama; saat nonaktif, deduplikasi dengan throttle diterapkan: item yang sama diselesaikan lagi dalam jendela throttle di bawah hanya ditandai sekali (episode backfill sebelumnya selalu dideduplikasi)",
    sys_trakt_dup_throttle: "Throttle Penandaan Ulang (detik)",
    sys_trakt_dup_throttle_desc:
        "Aktif saat 'Izinkan Penandaan Ulang' dinonaktifkan: item yang sama diselesaikan lagi dalam jumlah detik ini hanya ditandai sekali. Minimum 120 detik",
    sys_trakt_dup_throttle_invalid:
        "Pembatasan harus antara 0 dan 2.592.000 detik (30 hari); diperbaiki otomatis",
    sys_bangumi: "Pelacakan Bangumi.tv",
    sys_bangumi_sync_note:
        "Saat pemutaran selesai, tontonan Anda secara otomatis disinkronkan dengan Bangumi: mencapai ≥ 80% menandai episode saat ini sebagai ditonton, kurang dari itu tidak ditandai; episode lain dari musim yang sama yang telah Anda selesaikan di server media juga ditambahkan, tanpa menduplikasi yang sudah ada. Jika tidak ada yang ditandai (< 80% dan tidak ada riwayat), karya diatur ke status 'sedang menonton' hanya jika durasi pemutaran efektif ≥ 20 detik, jika tidak dilewati untuk mencegah penambahan tidak sengaja.",
    sys_bangumi_enabled: "Aktifkan Sinkronisasi Bangumi",
    sys_bangumi_enabled_desc:
        "Jika mati, tidak ada data tontonan yang disinkronkan ke Bangumi",
    sys_bangumi_host: "Aktifkan Host",
    sys_bangumi_host_desc:
        "Kata kunci host yang dipisahkan koma, kosong untuk menonaktifkan；mis. emby.local, 192.168.1",
    sys_bangumi_host_placeholder: "mis. localhost, 192.168., emby.example.com",
    sys_bangumi_user: "Nama Pengguna / UID",
    sys_bangumi_user_desc: "Nama pengguna bgm.tv atau angka di bgm.tv/user/123456",
    sys_bangumi_user_placeholder: "mis. 123456",
    sys_bangumi_token: "Token Akses",
    sys_bangumi_token_desc:
        "Dibuat di next.bgm.tv/demo/access-token — biarkan kosong untuk menonaktifkan",
    sys_bangumi_token_placeholder: "Biarkan kosong untuk menonaktifkan Bangumi",
    sys_bangumi_private: "Koleksi Privat",
    sys_bangumi_private_desc:
        "Sembunyikan entri yang baru disinkronkan dari profil publik Anda",
    sys_bangumi_genres: "Filter Genre",
    sys_bangumi_genres_desc:
        "Regex yang dicocokkan dengan genre serial; hanya serial yang cocok yang disinkronkan",
    sys_bangumi_genres_placeholder: "动画|anime",
    sys_bangumi_map: "Pemetaan ID",
    sys_bangumi_map_desc:
        "Sematkan serial atau film dari tmdb/imdb/tvdb ke objek Bangumi yang tepat; memiliki prioritas tertinggi. Tiga format musim: seluruh musim (S4), rentang episode tertutup (S5E1~S5E50, hanya episode 1–50), rentang terbuka (S5E51++, dari episode 51 dan seterusnya). E±N di sisi kanan menggeser indeks episode lokal ke nomor urut Bangumi. Contoh: tmdb:10000|type:tv|S4 -> bgm:20000|E+59; tmdb:10000|type:tv|S5E1~S5E50 -> bgm:20001; tmdb:10000|type:tv|S5E51++ -> bgm:20002; tmdb:10001|type:movie -> bgm:30000. Tanpa type disimpulkan dari musim (kehadiran musim = TV, jika tidak film)",
    map_placeholder: "tmdb:10000|type:tv|S4 -> bgm:20000|E+59",
    map_check: "Periksa dan Tambah",
    map_remove: "Hapus",
    map_copy: "Salin",
    map_group_add: "Grup Baru",
    map_group_name_placeholder: "Nama grup",
    map_group_add_confirm: "Buat",
    map_group_delete: "Hapus Grup",
    map_group_delete_confirm: 'Hapus grup "{name}" beserta semua pemetaannya?',
    map_item_delete_title: "Hapus Pemetaan",
    map_item_delete_confirm: "Hapus entri ini?\n{entry}",
    map_group_default_label: "Default",
    map_export: "Ekspor",
    map_export_done: "Pemetaan diekspor",
    map_import: "Impor",
    map_import_prefer: "Utamakan yang diimpor (timpa konflik lokal)",
    map_import_done: "Impor selesai: {added} ditambahkan, {replaced} diganti",
    map_import_url: "Impor dari URL",
    map_import_url_placeholder: "https://example.com/bangumi_map.json",
    map_import_url_confirm: "Impor",
    cfg_backup_busy: "Sedang mencadangkan…",
    cfg_write_in_progress:
        "Perubahan pengaturan lain masih disimpan — coba lagi sebentar lagi",
    cfg_importing: "Sedang mengimpor…",
    bgm_auto_mark_subject_watched: "Tandai Ditonton Otomatis",
    bgm_auto_mark_subject_watched_desc:
        "Secara otomatis menandai seluruh entri sebagai Ditonton saat semua episode utamanya ditandai telah ditonton",
    bgm_history_follow_media_server: "Riwayat Mengikuti Server Media",
    bgm_history_follow_media_server_desc:
        "Saat satu musim server media memetakan ke beberapa koleksi Bangumi, koleksi sebelumnya yang ditandai telah diputar oleh server juga diisi. Saat nonaktif, hanya koleksi episode yang sedang ditonton yang diisi.",
    bgm_date_preference: "Tanggal Tayang untuk Pencocokan Episode",
    bgm_date_preference_desc:
        "Sumber tanggal tayang untuk mencocokkan episode secara akurat saat musim di server media berbeda dari koleksi Bangumi (mis. arc terpisah, film, atau seri panjang berkelanjutan). TMDB memperbaiki nomor episode yang salah akibat metadata lokal.",
    bgm_date_preference_emby: "Server Media (Bawaan)",
    bgm_date_preference_tmdb: "TMDB",
    bgm_mark_watching: "Tandai Sedang Ditonton",
    bgm_mark_watching_desc:
        "Aktif: penayangan sebagian menandai karya sebagai sedang ditonton. Nonaktif: status diperbarui hanya setelah episode selesai ditonton.",
    map_err_empty: "Masukkan pemetaan",
    map_err_format: "Format salah — 'LHS -> RHS' diharapkan",
    map_err_provider: "Penyedia tidak dikenal; hanya tmdb / imdb / tvdb yang didukung",
    map_err_provider_id: "ID salah (tmdb/tvdb numerik, imdb dimulai dengan tt)",
    map_err_type: "type harus tv atau movie",
    map_err_season: "Musim salah; bilangan bulat positif seperti S4 diharapkan",
    map_err_ep_range:
        "Rentang episode tidak valid; gunakan S5E106~S5E157 (tertutup) atau S5E158++ (terbuka); awal tidak boleh lebih besar dari akhir",
    map_err_subject: "ID objek Bangumi salah; bilangan bulat positif diharapkan",
    map_err_offset:
        "Offset episode salah; bilangan bulat seperti E+59 atau E-3 diharapkan",
    map_err_movie_season: "Film tidak boleh memiliki offset musim atau episode",
    map_err_duplicate: "Pemetaan identik sudah ada",
    sync_refresh: "Perbarui Otorisasi",
    sync_refreshing: "Memperbarui…",
    sync_authorize_opened: "Halaman otorisasi dibuka — selesaikan di browser",
    sync_auth_valid: "Otorisasi valid",
    sync_start_service_first: "Mulai layanan terlebih dahulu",
    sync_refresh_confirm_title: "Perbarui Otorisasi",
    sync_refresh_confirm_message:
        "Perbarui otorisasi secara manual sekarang? Jika token saat ini tidak valid, halaman otorisasi akan terbuka di browser Anda.",
    sync_refresh_confirm_ok: "Perbarui",
    sync_test: "Uji Otorisasi",
    sync_test_desc: "Periksa apakah kredensial saat ini berfungsi",
    sync_testing: "Menguji…",
    sync_test_ok: "Otorisasi berfungsi",
    sync_test_fail:
        "Otorisasi gagal — konfigurasi mungkin salah atau belum diotorisasi. Tekan 'Perbarui Otorisasi' di kanan atas.",
    sync_incomplete:
        "Konfigurasi tidak lengkap — isi kolom yang diperlukan sebelum menguji",

    // Config tab
    page_config: "Konfigurasi",
    cfg_file_title: "File Konfigurasi",
    cfg_backup_title: "Cadangan dan Pemulihan",
    cfg_backup_now: "Cadangkan Sekarang",
    cfg_backup_now_desc:
        "Kemas konfigurasi saat ini ke dalam cadangan zip dengan cap waktu",
    cfg_backup_done: "Konfigurasi dicadangkan",
    cfg_backup_list: "Cadangan",
    cfg_backup_list_desc: "Menyimpan hingga 5 cadangan — saat ini {count}",
    cfg_backup_empty: "Belum ada cadangan",
    cfg_view: "Lihat",
    cfg_restore: "Pulihkan",
    cfg_delete: "Hapus",
    cfg_import: "Impor Cadangan",
    cfg_import_desc: "Impor dan pulihkan konfigurasi dari file zip eksternal",
    cfg_restore_done: "Konfigurasi dipulihkan",
    cfg_restore_confirm_title: "Pulihkan Konfigurasi",
    cfg_restore_confirm_message:
        "Timpa konfigurasi saat ini dengan cadangan '{name}'? Tindakan ini tidak dapat dibatalkan.",
    cfg_restore_progress_title: "Memulihkan konfigurasi",
    cfg_restore_progress_message:
        "Konfigurasi sedang ditulis dan diterapkan ke layanan lokal. Biarkan aplikasi tetap terbuka hingga selesai.",
    cfg_restore_progress_label: "Menerapkan konfigurasi {progress}%",
    cfg_restore_progress_waiting: "Menyelesaikan penerapan konfigurasi…",
    cfg_restore_failed_title: "Pemulihan gagal",
    cfg_restore_error_ack: "OK",
    cfg_restore_error_read:
        "File cadangan tidak dapat dibaca. Periksa apakah file masih ada dan dapat diakses.",
    cfg_restore_error_zip:
        "File cadangan tidak dapat diurai. Pilih zip cadangan konfigurasi yang valid.",
    cfg_restore_error_missing_config:
        "Cadangan tidak berisi konten konfigurasi. Pilih file cadangan yang benar.",
    cfg_restore_error_invalid_config:
        "Format konfigurasi dalam cadangan tidak valid. Konfigurasi saat ini tidak ditimpa.",
    cfg_restore_error_write:
        "Konfigurasi tidak dapat ditulis. Periksa ruang disk dan izin file, lalu coba lagi.",
    cfg_restore_error_apply:
        "Konfigurasi telah ditulis, tetapi tidak dapat diterapkan ke layanan lokal. Mulai ulang aplikasi dan periksa konfigurasi.",
    cfg_restore_error_internal:
        "Tugas pemulihan berhenti tak terduga. Mulai ulang aplikasi dan coba lagi.",
    cfg_restore_error_generic: "Konfigurasi tidak dapat dipulihkan. Coba lagi nanti.",
    cfg_import_confirm_title: "Impor dan Pulihkan Konfigurasi",
    cfg_import_confirm_message:
        "Impor cadangan ini dan timpa konfigurasi saat ini? Tindakan ini tidak dapat dibatalkan.",
    cfg_delete_confirm_title: "Hapus Cadangan",
    cfg_delete_confirm_message: "Hapus cadangan '{name}'?",
    cfg_reset_title: "Reset",
    cfg_reset: "Reset ke Default",
    cfg_reset_desc: "Pulihkan semua pengaturan ke nilai default",
    cfg_reset_done: "Konfigurasi direset ke default",
    cfg_reset_confirm_title: "Reset Konfigurasi",
    cfg_reset_confirm_message:
        "Reset ke konfigurasi default? Konfigurasi saat ini akan ditimpa — tindakan ini tidak dapat dibatalkan.",
    cfg_update_title: "Pembaruan",
    cfg_update_auto: "Periksa Pembaruan Otomatis",
    cfg_update_auto_desc:
        "Periksa versi baru di GitHub saat startup dan tampilkan prompt di ikhtisar",
    cfg_update_channel: "Saluran pembaruan",
    cfg_update_channel_desc:
        "Stable mengikuti rilis upstream; Nightly mengikuti build pengembangan sambil tetap menampilkan rilis stabil upstream yang lebih baru",
    cfg_update_channel_stable: "Stable",
    cfg_update_channel_nightly: "Nightly",
    cfg_update_check: "Periksa Sekarang",
    cfg_update_check_desc: "Periksa versi yang lebih baru di GitHub sekarang",
    cfg_update_checking: "Memeriksa…",
    cfg_update_check_failed: "Gagal memeriksa pembaruan. Coba lagi nanti.",
    cfg_update_available: "Versi baru v{version} ditemukan",
    cfg_update_latest: "Anda memiliki versi terbaru v{version}",
    cfg_update_current_ver: "Versi saat ini",
    cfg_update_latest_ver: "Versi terbaru",
    cfg_update_up_to_date: "Sudah terkini",
    cfg_update_install: "Unduh & Pasang",

    // Update banner
    ov_update_available: "Versi baru v{version} tersedia",
    ov_update_action: "Pasang pembaruan",
    ov_update_dismiss: "Lewati Versi Ini",
    ov_update_downloading: "Mengunduh pembaruan…",
    ov_update_failed: "Pembaruan gagal",
    ov_update_rate_limited:
        "Batas permintaan GitHub tercapai. Coba lagi nanti atau ganti node jaringan.",
    ov_update_checksum_mismatch:
        "Verifikasi integritas paket gagal (SHA-256 tidak cocok). Pemasangan dibatalkan; silakan coba lagi.",
    ov_update_extracting: "Mengekstrak pembaruan…",
    ov_update_installing: "Memasang versi baru…",
    ov_update_completed: "Diperbarui ke {version}",
    ov_update_in_progress: "Pembaruan sudah berlangsung",
    sys_privacy: "Privasi",
    sys_no_progress: "Nonaktifkan Pelaporan Kemajuan Real-time",
    sys_no_progress_desc:
        "Tidak ada heartbeat kemajuan ke Emby/Jellyfin selama pemutaran; saat keluar posisi akhir dilaporkan bila di bawah ambang selesai, jika tidak item ditandai sebagai ditonton",
    sys_brand_logo: "Tampilkan Area Merek",
    sys_brand_logo_desc:
        "Menyembunyikan teks nama merek di samping ikon Kiseki pada bilah atas; ikonnya sendiri tetap tombol layanan lokal",
    sys_brand_name: "Nama Merek",
    sys_brand_name_desc:
        "Biarkan kosong untuk otomatis memakai nama merek bawaan yang dilokalkan",
    sys_app_icon: "Ikon Kustom",
    sys_app_icon_desc:
        "Pilih gambar PNG untuk ikon merek di jendela; resolusi minimum 512x512",
    sys_app_icon_choose: "Pilih Gambar",
    sys_app_icon_reset: "Reset",
    sys_app_icon_saved: "Ikon diperbarui",
    sys_app_icon_reset_done: "Ikon default dipulihkan",
    sys_app_icon_too_small:
        "Resolusi gambar terlalu rendah ({size}); minimal 512x512 diperlukan",
    sys_app_icon_invalid: "Pilih gambar PNG yang valid",
    sys_ui_style: "Gaya Visual",
    sys_ui_style_desc: "Gaya khas Kiseki (12 palet lama tetap tersedia)",
    sys_ui_style_classic: "Obsidian",
    sys_ui_style_charcoal: "Charcoal",
    sys_ui_style_slate: "Slate",
    sys_live_backdrop: "Blur Latar Langsung",
    sys_live_backdrop_desc:
        "Saat mati, aplikasi memakai material statis agar scroll tetap stabil; saat aktif, konten di balik jendela benar-benar diblur dan membutuhkan performa lebih tinggi",
    sys_material_blur: "Blur Latar",
    sys_material_blur_desc:
        "Sesuaikan radius blur material; nilai lebih tinggi membuat konten di bawah jendela lebih buram",
    sys_center_nav: "Pusatkan Sidebar",
    sys_center_nav_desc: "Pusatkan tab sidebar secara vertikal sebagai grup",

    // Log levels
    log_error: "Error — hanya kegagalan",
    log_warn: "Warn — kondisi tidak normal",
    log_info: "Info — operasi normal sehari-hari",
    log_debug: "Debug — debugging",
    log_trace: "Trace — detail lengkap",

    // Logs page
    page_logs: "Log",
    logs_app: "Log Aplikasi",
    logs_mpv: "Log mpv",
    logs_filter: "Filter…",
    logs_clear: "Bersihkan",
    logs_clear_confirm: "Yakin bersihkan?",
    logs_clearing: "Membersihkan…",
    logs_clear_failed: "Gagal membersihkan log",
    logs_clear_failed_detail:
        "Gagal membersihkan log: {kind}, tahap: {stage}, jalur: {path}",
    logs_bottom: "↓ Ke Bawah",
    logs_empty: "Menunggu output log…",
    logs_no_mpv: "Log mpv tidak ditemukan — klik 'Pilih Log mpv' untuk memuat",
    logs_lines: "baris",
    logs_lines_one: "baris",
    logs_loading_older: "Memuat log yang lebih lama…",
    logs_scroll_older: "Gulir ke atas untuk memuat log yang lebih lama",
    logs_open_folder: "Buka Folder Log",
    logs_pick_mpv: "Pilih Log mpv",
    logs_reset_mpv: "Reset ke Default",
    logs_reset_mpv_title: "Kembali ke log mpv default di folder log",
    logs_anon: "Anonim",
    logs_anon_title:
        "Menyembunyikan ID perangkat, token, IP, ID pengguna, URL host, dan nama pengguna Bangumi / Trakt hanya dalam tampilan, berguna untuk berbagi tangkapan layar; file log tidak diubah — sensor file masih dikendalikan oleh toggle 'Teks Sensitif'",

    // About modal
    about_thanks: "Terima Kasih",
    about_thanks_desc: "atas inspirasi tanpa henti",
    about_version_label: "Versi",

    // Autostart toasts
    autostart_on: "Startup saat login diaktifkan",
    autostart_off: "Startup saat login dinonaktifkan",

    // Font size options
    font_12: "12px (kompak)",
    font_13: "13px (default)",
    font_14: "14px (nyaman)",
    font_15: "15px (besar)",
    font_16: "16px (sangat besar)",

    // Download
    page_download: "Unduhan",
    dl_folder: "Folder Unduhan",
    dl_folder_desc: "Biarkan kosong untuk menggunakan folder default sistem",
    dl_browse: "Jelajahi…",
    dl_placeholder: "",
    dl_path_error: "Jalur tidak ada, periksa input Anda",

    // Bangumi duplicate throttle
    sys_bangumi_dup: "Izinkan Penandaan Duplikat",
    sys_bangumi_dup_desc:
        "Saat diaktifkan, menandai ulang episode/film yang sama setiap kali Anda selesai menontonnya; saat dinonaktifkan, deduplikasi dengan pembatasan aktif: entri yang sama hanya ditandai sekali dalam jendela pembatasan yang diatur di bawah",
    sys_bangumi_dup_throttle: "Waktu pembatasan penandaan duplikat (detik)",
    sys_bangumi_dup_throttle_desc:
        "Aktif saat Izinkan Penandaan Duplikat dinonaktifkan: entri yang sama dicatat maksimal sekali dalam detik ini; minimal 120 detik",
    sys_bangumi_dup_throttle_invalid:
        "Pembatasan harus antara 0 dan 2.592.000 detik (30 hari); diperbaiki otomatis",

    // TMDB
    sys_tmdb: "Integrasi TMDB",
    sys_tmdb_key: "Kunci API",
    sys_tmdb_key_desc:
        "Kunci API TMDB untuk mengambil metadata yang hilang dari server media saat sinkronisasi.",
    sys_tmdb_api_link: "Buat kunci API",
    sys_tmdb_key_placeholder: "",

    // ── Brand refresh (v7) — English fallback ────────────────────────────────
    nav_top_overview: "Beranda",
    nav_top_play: "Play",
    nav_top_sync: "Sync",
    nav_top_logs: "Logs",
    nav_top_prefs: "Prefs",
    sub_player: "Player",
    sub_version_prefer: "Versi & Subtitel",
    sub_bangumi: "Bangumi",
    sub_trakt: "Trakt",
    sub_logs_app: "Kiseki Log",
    sub_logs_mpv: "mpv Log",
    sub_prefs_system: "Sistem",
    sub_prefs_network: "Jaringan & Unduhan",
    sub_prefs_config: "Config File",
    topbar_brand_running_tip: "Click to stop the local service ({addr} · up {uptime})",
    topbar_brand_stopped_tip: "Click to start the local service",
    sys_ui_style_kiseki: "Kiseki (default)",
    sys_nav_style: "Topbar Navigation Style",
    sys_nav_style_desc: "Soft capsule or borderless subtle glow",
    sys_nav_style_boxed: "Soft capsule",
    sys_nav_style_flat: "Borderless",
    sys_bg_atmos: "Background Atmosphere",
    sys_bg_atmos_desc: "Clean / faint corner haze / blurred top mist",
    sys_bg_atmos_none: "Clean (default)",
    sys_bg_atmos_corners: "Faint corner haze",
    sys_bg_atmos_mist: "Blurred top mist",
    sys_motion_level: "Motion",
    sys_motion_level_desc:
        "Controls logo transitions, dial rotation, and view animations; follows system reduced motion",
    sys_motion_level_flow10: "Standard",
    sys_motion_level_static: "Reduced (static)",
    sys_pause_dial_on_blur: "Pause dial when unfocused",
    sys_pause_dial_on_blur_desc:
        "Pause the home dial rings while another app has focus to reduce overhead. Turn off to keep spinning when visible (always paused when minimized).",
    sys_topbar_status: "Show port and uptime in the topbar",
    sys_topbar_status_desc:
        "Shows the local address and uptime next to the Kiseki icon; when off they stay in the hover tooltip",
    net_proxy_section: "Proxy",
    net_download_section: "Download & Preload",
    ov_day_today: "Today",
    ov_day_yesterday: "Yesterday",
    ov_recent_sync_partial: "Partial sync",
    ov_target_unmatched: "Unmatched · bind mapping",
    ov_target_search: "Search",
    ov_target_backfill_items: "+{count} backfilled",
    ov_diag_copy: "Copy diagnostic",
    ov_diag_copy_tip: "Copy a sanitized diagnostic snapshot for bug reports",
    ov_diag_copied: "Diagnostic copied",
    ov_diag_copy_failed: "Failed to copy diagnostic",
    ov_empty_stopped_title: "Local service stopped",
    ov_empty_stopped_sub:
        "Click the Kiseki icon in the top-left corner to start the local service again.",
    ov_empty_waiting_title: "Waiting for your trail",
    ov_empty_waiting_sub:
        "Start playing on Emby or Jellyfin in your browser and sync records will quietly gather here.",
    ov_home_facade_records_sub: "Setelah tirai turun, momen ini tetap tinggal.",
    ov_home_timeline_lift: "Lihat Timeline",
    ov_home_curtain_pull: "Tampilkan dial",
    ov_empty_ready_title: "Local bridge ready",
    ov_empty_ready_sub:
        "No sync service is enabled, so Kiseki simply hands browser playback to your local player.",
    ov_empty_ready_cta: "Enable Bangumi / Trakt sync →",
    logs_diag_copy: "Copy recent failure diagnostic",
    logs_diag_copy_tip:
        "Copy the sanitized Markdown snapshot of the latest Bangumi failure",
    logs_diag_copied: "Diagnostic copied",
    logs_diag_none: "No recent failure diagnostic to copy",
    test_connection: "Test connection",
    sys_trakt_connection: "Trakt Connection",
    sys_trakt_connection_desc:
        "Sign in with the built-in Kiseki app in one click — no keys required",
    sys_trakt_credentials: "Trakt Credentials",
    sys_trakt_custom_client_desc: "Currently using the app you registered on Trakt",
    trakt_login: "Sign in to Trakt",
    trakt_login_waiting: "Waiting for browser confirmation…",
    trakt_login_cancel: "Cancel",
    trakt_login_code_hint: "If the code is not filled in: {code} (click to copy)",
    trakt_login_opened: "Activation page opened in your browser — please confirm",
    trakt_login_failed: "Trakt sign-in failed",
    trakt_code_copied: "Code copied",
    trakt_connected: "Connected",
    trakt_connected_user: "Connected · @{username}",
    trakt_reauth: "Sign in again",
    trakt_switch_builtin: "Switch to built-in Kiseki login",
    trakt_switched_builtin: "Switched to the built-in Kiseki login",
    trakt_custom_client_tag: "Custom Client ID",
    trakt_advanced_title: "Advanced: use a custom Trakt API app",
    trakt_advanced_desc:
        "Only needed if you want to use an app you registered on trakt.tv",
    trakt_invalid_client:
        "This Client ID is no longer valid — switch to the built-in Kiseki login in one click.",
    trakt_invalid_client_custom:
        "This Client ID is no longer valid — check the Client ID and Client Secret of your own Trakt app under Advanced.",
    trakt_no_client:
        "This build ships without a Trakt Client ID; enter your own app Client ID here.",
    trakt_attribution: "Kiseki uses Trakt but is not endorsed or certified by Trakt.",
    trakt_status_expired: "The code expired, please sign in again",
    trakt_status_denied: "Authorization was denied in the browser",
    trakt_status_error: "Something went wrong during authorization",

    // Settings polish
    field_show: "Show",
    field_hide: "Hide",
    close_label: "Close",
    tag_expand_more: "+{count} ▾",
    tag_collapse: "Collapse ▴",
    bgm_test_short: "Test",
    bgm_group_sync: "Matching & Sync",
    bgm_group_mapping: "Custom Subject Mapping",
    bgm_group_advanced: "Advanced",
    trakt_not_connected_title: "Trakt account not connected",
    trakt_not_connected_desc: "Sign in to sync your viewing history automatically",

    // Phase 10 visual polish & modernized settings
    sys_accent_color: "Accent Color",
    sys_accent_color_desc:
        "Monochrome ink by default, or pick any tint from the palette for active controls",
    accent_mono: "Monochrome (default)",
    accent_lavender: "Lavender",
    accent_rose: "Rose",
    accent_cobalt: "Cobalt",
    accent_amber: "Amber",
    accent_teal: "Teal",
    accent_coral: "Coral",
    accent_custom: "Custom color",
    sync_host_scope: "Active Servers",
    sync_host_scope_desc:
        "Applies to all Emby / Jellyfin servers by default, or restrict to specific domains",
    sync_host_scope_all: "All servers",
    sync_host_scope_custom: "Specific domains",
    tag_add_duplicate: "Entri duplikat dilewati",
    tag_add_invalid: "Masukkan entri yang valid",
    tag_add_failed: "Gagal menyimpan — entri Anda tetap dipertahankan; coba lagi",
    sync_host_scope_wildcard:
        "“.” berarti semua server dan tidak dapat ditambahkan di sini — pilih “Semua server” di atas atau hapus",
    trakt_queued: "Dalam antrean: {action} — berjalan setelah perubahan saat ini selesai",
    trakt_queued_cancel: "Batalkan antrean",
    trakt_queued_dropped: "Tindakan dalam antrean dibatalkan: {action}",
    vp_filter_empty: "Not configured",
    vp_filter_edit: "Edit rule",
    unit_eps: "eps",
    unit_eps_one: "ep",
    unit_items: "items",
    unit_items_one: "item",
    unit_files: "files",
    unit_files_one: "file",
    trakt_limit_hint:
        "If Trakt says you hit the connected-apps limit, revoke an old app under Trakt Connected Apps and try again.",
    ov_addr_copied: "Copied {addr}",
    ov_copy_addr_tip: "Click to copy {addr}",
    ov_dial_start_tip: "Click to start the local service",
    ov_dial_stop_tip: "Click to stop the local service",
    ov_node_open_tip: "Open in {server}",
    ov_unmatched_short: "Unmatched",
    ov_search_in_bgm: "Search “{title}” on Bangumi",
    logs_latest: "↓ Latest",

    // Navigation shell, timeline polish & appearance options
    sys_nav_layout: "Tata Letak Navigasi",
    sys_nav_layout_desc:
        "Gunakan bilah atas secara default, atau beralih ke bilah samping yang dapat diciutkan",
    sys_nav_layout_topbar: "Bilah atas",
    sys_nav_layout_console: "Bilah samping",
    sys_platform_columns: "Kolom Platform",
    sys_platform_columns_desc:
        "Alur sebaris ringkas secara bawaan, atau kolom tetap sejajar menurut Bangumi / Trakt",
    sys_platform_columns_compact: "Ringkas",
    sys_platform_columns_equal: "Kolom sama lebar",
    sys_air_depth: "Kedalaman Udara",
    sys_air_depth_desc: "Sorotan atas netral dan suasana bawah samar",
    side_collapse: "Ciutkan bilah samping",
    side_expand: "Bentangkan bilah samping",
    ov_day_meta: "{date} · {count} item",
    ov_day_meta_one: "{date} · {count} item",
    ov_day_count: "{count} item",
    ov_day_count_one: "{count} item",
    ov_day_fail_count: "{count} gagal",
    ov_day_fail_jump_tip: "Loncat ke catatan gagal hari ini",
    ov_today_digest: "Hari ini",
    ov_today_tick_failed: "Sinkronisasi gagal",
    ov_recent_sync_extra_items: "Diisi ulang {count} item",
    ov_recent_sync_extra_items_one: "Diisi ulang {count} item",

    // Settings IA & unified proxy
    sub_prefs_appearance: "Tampilan",
    sub_sync_records: "Riwayat & Notifikasi",
    sub_logs_settings: "Pengaturan Log",
    pl_playlist: "Daftar Putar",
    app_group_theme: "Tema & Warna",
    app_group_layout: "Navigasi & Tata Letak",
    app_group_display: "Tampilan & Tipografi",
    app_group_motion: "Atmosfer & Gerakan",
    net_proxy_address: "Alamat Proxy",
    net_proxy_address_desc:
        "Berlaku untuk permintaan HTTP/HTTPS dan mpv. Mendukung http://, https://, atau host:port (default http://); SOCKS5 belum didukung. Kosongkan untuk menonaktifkan",
    net_proxy_err_scheme:
        "Skema proxy {scheme}:// tidak didukung — gunakan http:// atau https://",
    net_proxy_err_invalid:
        "Format alamat proxy tidak valid — masukkan mis. 127.0.0.1:7890 atau http://127.0.0.1:7890",
    net_proxy_https_notice:
        "https:// terhubung via TLS ke server proxy itu sendiri (proxy lokal biasanya memakai http://), dan dukungan mpv untuk proxy https:// terbatas",
    net_proxy_legacy_split_notice:
        "Konfigurasi proxy HTTP/HTTPS terpisah versi lama masih aktif; tekan Enter atau klik Gabungkan & Simpan",
    net_proxy_unify_save: "Gabungkan & Simpan",
    net_proxy_legacy_single_notice:
        "Only one legacy proxy field is set: API requests use it only for that protocol, but mpv already uses it for all media (including HTTP and private-network targets, with no bypass). Press Enter or click Unify & Save to apply it to both HTTP and HTTPS",
    sys_silent_start_disabled_desc:
        "Aktifkan mulai otomatis terlebih dahulu — mulai senyap hanya berlaku saat login; peluncuran manual tetap menampilkan jendela utama",
};
