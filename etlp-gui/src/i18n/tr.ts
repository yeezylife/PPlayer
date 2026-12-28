import { zhCN } from "./zh-CN";

export const tr: typeof zhCN = {
    ...zhCN,
    ov_recent_sync: "Son Eşitleme",
    ov_recent_sync_clear: "Temizle",
    ov_recent_sync_empty: "Son eşitleme etkinliği yok",
    ov_recent_sync_completed: "İzleme eşitlemesi",
    ov_recent_sync_backfill: "Geçmiş tamamlama",
    ov_recent_sync_already: "Zaten izlendi",
    ov_recent_sync_failed: "Senkronizasyon hatası",
    ov_recent_sync_open_mapping_tip: "Kural eklemek için Bangumi ID eşlemesini aç",
    ov_recent_sync_search_bangumi: "Bangumi'de {target} ara",
    ov_recent_sync_open_link_tip: "Bağlantıyı aç",
    ov_recent_sync_multi_bgm: "{count} Bangumi kaydı",
    ov_recent_sync_movie: "Film",
    ov_recent_sync_plus_eps: "+{count} böl.",
    sys_notifications: "Bildirimler",
    sys_sync_notify_mode: "Eşitleme Sonucu Bildirimleri",
    sys_sync_notify_mode_desc:
        "Bangumi / Trakt eşitleme sonuçları için masaüstü bildirimlerinin gösterilip gösterilmeyeceğini kontrol eder (oturum başına en fazla bir açılır pencereye toplanır)",
    sys_sync_notify_off: "Kapalı",
    sys_sync_notify_failure_only: "Yalnızca Hatalar",
    sys_sync_notify_all: "Tüm Sonuçlar",

    // App
    app_name: "Genshin",

    // Nav
    nav_overview: "Genel Bakış",
    nav_player: "Oynatıcı",
    nav_version_prefer: "Sürüm",
    nav_network: "Ağ",
    nav_config: "Yapılandırma",
    nav_system: "Sistem",
    nav_logs: "Günlükler",
    nav_sec_play: "Oynatma",
    nav_sec_settings: "Ayarlar",
    nav_sec_sync: "Senkronizasyon",
    nav_bangumi: "Bangumi",
    nav_trakt: "Trakt",
    nav_sec_debug: "Hata Ayıklama",
    nav_download: "İndirmeler",

    // Common
    add: "Ekle",
    add_placeholder: "Yazın ve eklemek için Enter'a basın",
    open_dir: "Klasörü Aç",
    loading: "Yapılandırma yükleniyor…",

    // Overview
    page_overview: "Genel Bakış",
    ov_service: "Yerel Servis",
    ov_running: "Çalışıyor",
    ov_stopped: "Durduruldu",
    ov_port: "Port",
    ov_port_desc: "Yerel dinleme adresi",
    ov_uptime: "Çalışma Süresi",
    ov_uptime_desc: "Servis başlatılmasından bu yana",
    ov_address: "Adres",
    ov_address_desc: "Yalnızca localhost",
    ov_config: "Yapılandırma",
    ov_config_file: "Yapılandırma Dosyası",
    ov_config_file_desc: "Görüntüle veya harici düzenleyicide aç",
    ov_edit_config: "Yapılandırmayı Düzenle",
    ov_restart: "Servisi Yeniden Başlat",
    ov_restart_desc:
        "Servisi durdur, kaynakları serbest bırak ve en son yapılandırmayla yeniden başlat",
    ov_about: "Hakkında",
    ov_about_desc: "Sürüm bilgisi ve açık kaynak teşekkürleri",
    ov_view: "Görüntüle",
    ov_start: "Başlat",
    ov_stop: "Durdur",

    // Toasts
    toast_started: "Servis {port} portunda başlatıldı",
    toast_stopped: "Servis durduruldu",
    toast_restarted: "Servis {port} portunda yeniden başlatıldı",
    toast_start_failed: "Servis başlatılamadı",
    toast_stop_failed: "Servis durdurulamadı",
    toast_restart_failed: "Servis yeniden başlatılamadı",
    toast_open_failed: "Açılamadı",
    sync_not_configured: "Henüz yapılandırılmadı — önce alanları doldurun",

    // Player
    page_player: "Oynatıcı",
    pl_type: "Oynatıcı Türü",
    pl_type_desc: "Yerel medya oynatıcı seçin",
    pl_startup: "Başlatma Seçenekleri",
    pl_fullscreen: "Tam Ekran",
    pl_fullscreen_desc: "Oynatıcıyı tam ekran modunda başlat",
    pl_mute: "Sessiz Başlat",
    pl_mute_desc: "Sessiz başlat (mpv --mute=yes)",
    pl_pretty_title: "Güzel Başlık",
    pl_pretty_title_desc: "Oynatıcı pencere başlığının başına sunucu adını ekle",
    pl_kill_start: "Başlatmada Sonlandır",
    pl_kill_start_desc: "Başlatmada mevcut oynatıcı işlemlerini sonlandır",
    pl_path: "Oynatıcı Yolu",
    pl_path_desc:
        "İsteğe bağlı — sistem PATH'indeki oynatıcıyı kullanmak için boş bırakın",
    pl_browse: "Gözat…",
    pl_path_error: "Yol bulunamadı — girişi kontrol edin",
    pl_progress_support:
        "İlerleme raporlaması: mpv / IINA tam desteklenir — oynatma sırasında gerçek zamanlı güncellemeler, çıkışta devam pozisyonu kaydı, izlendi olarak işaretleme, Trakt / Bangumi ile senkronizasyon ve bölüm bazında takip. Diğer oynatıcılar yalnızca son pozisyonu kaydeder ve çıkışta senkronize eder, gerçek zamanlı raporlama yoktur; VLC tüm sezonu arka arkaya oynatır, MPC ve dandanplay tek bölüm içindir, PotPlayer'da pozisyon okuma yalnızca Windows'ta çalışır",

    // Version prefer
    page_vp: "Sürüm Tercihi",
    vp_priority: "Sürüm Öncelik Sırası",
    vp_keywords: "Sürüm Etiketleri",
    vp_keywords_desc:
        "Aynı bölüm için birden fazla dosya olduğunda, yolu bu listedeki en üst etiketi içeren dosya seçilir. Örnek: «TeamX → GroupA → StreamB» — üç sürüm de mevcutsa TeamX seçilir; yoksa GroupA; ve devam eder",
    vp_keywords_placeholder: "örn. TeamX, GroupA, StreamB",
    vp_playlist: "Oynatma Listesine Uygula",
    vp_playlist_desc: "Oynatma listesi oluştururken sürüm tercihini kullan",
    vp_subtitle: "Altyazı Tercihi",
    vp_sub_priority: "Altyazı Önceliği",
    vp_sub_priority_desc: "Altyazı parça anahtar kelimelerini sırayla eşleştir",
    vp_sub_priority_placeholder: "örn. Simplified, CHS",
    vp_sub_extract: "Sürümler Arası Altyazı Çıkarımı",
    vp_sub_extract_desc: "Mevcut sürümde altyazı yoksa diğer sürümlerden altyazı çıkar",
    vp_sub_extract_placeholder: "örn. CHS, Simplified",
    vp_limits: "Oynatma Listesi Sınırları",
    vp_max_eps: "Oturum Başına Maks. Bölüm",
    vp_max_eps_desc:
        "Bu sınıra ulaşıldığında bölümler kesilir; 0 veya boş sınırsız anlamına gelir (önerilen: 10–100)",
    vp_last_ep: "Son Bölümde Durdur",
    vp_last_ep_desc:
        "Açık: sezonun son bölümü oynatılırken liste oluşturulmaz ve yalnızca bu bölüm açılır (sonrası yok); Kapalı: liste her zaman oluşturulur (mevcut + sonraki bölümler)",
    vp_filter: "Sürüm Parmak İzi",
    vp_filter_desc:
        "Geçerli oynatma dosyasının yolundan sürüm özelliklerini «parmak izi» olarak çıkarır. Yalnızca tam olarak aynı özellik kümesiyle eşleşen bölümler oynatma listesine eklenir, böylece tüm sezon aynı sürüme kilitlenir. Örnek: regex mevcut dosyada «TeamX» ve «1080p» ile eşleşirse, yalnızca her iki kelimeyi de içeren bölümler dahil edilir (boş bırakın = devre dışı)",
    vp_filter_placeholder: "örn. |TeamX|1080p|CHS",
    vp_filter_valid: "Geçerli regex",
    vp_filter_invalid: "Geçersiz regex",

    // Network
    page_network: "Ağ",
    net_proxy_http: "HTTP Proxy",
    net_proxy_https: "HTTPS Proxy",
    net_proxy_socks5: "SOCKS5 Proxy",
    net_proxy_desc:
        "Sadece host:port girin; tam URL yapıştırarak şemayı otomatik algılayın; devre dışı için boş bırakın",
    net_proxy_https_desc:
        "Şifreli (HTTPS) bağlantılar için kullanılır; boşsa HTTP proxy'ye döner; HTTP ile aynı format",
    net_proxy_socks5_desc:
        "Tüm protokol trafiğini proxy'ler; HTTP tüneli olmayan ağlar için idealdir; devre dışı bırakmak için boş bırakın",
    net_proxy_enabled: "Proxy'yi Etkinleştir",
    net_proxy_enabled_desc:
        "Devre dışıyken URL korunur ancak tüm bağlantılar doğrudan yapılır; özel IP'ler (192.168.x, 10.x) her zaman otomatik olarak atlanır",
    net_skip_tls: "TLS Doğrulamasını Atla",
    net_skip_tls_desc: "Öz imzalı sertifikalı medya sunucuları için — güvensiz",
    net_redirect: "Yönlendirme Tespiti",
    net_redirect_hosts: "Yönlendirme Kontrol Ana Bilgisayarları",
    net_redirect_hosts_desc:
        "Bu ana bilgisayarların akış URL'leri oynatıcıya gönderilmeden önce 30x yönlendirme için kontrol edilir (varsayılan olarak boş)",

    // System
    page_system: "Sistem",
    sys_appearance: "Görünüm",
    sys_theme: "Tema",
    sys_theme_desc: "Açık, koyu veya sisteme göre",
    sys_lang: "Dil",
    sys_lang_desc: "Arayüz dili",
    sys_theme_system: "Sistem",
    sys_theme_light: "Açık",
    sys_theme_dark: "Koyu",
    sys_lang_system: "Sistem",
    sys_display: "Ekran",
    sys_font_size: "Yazı Tipi Boyutu",
    sys_font_size_desc: "Arayüz metin boyutunu ayarla",
    sys_zoom: "Arayüz Yakınlaştırma",
    sys_zoom_desc: "HiDPI / yüksek çözünürlük için genel ölçekleme — geçerli DPR: {dpr}",
    sys_font: "Arayüz Yazı Tipi",
    sys_font_desc: "Arayüz yazı tipini seçin",
    sys_font_default: "Varsayılan (system-ui)",
    sys_startup: "Başlangıç",
    sys_autostart: "Oturum Açmada Başlat",
    sys_autostart_desc: "Sistem oturumu açıldığında uygulamayı otomatik başlat",
    sys_silent_start: "Sessiz Başlangıç",
    sys_silent_start_desc:
        "Ana pencere gösterilmeden sistem tepsisinde gizli başlat (oturum açmada başlatmayla daha sessiz)",
    sys_service: "Local Service",
    sys_listen_port: "Listen Port",
    sys_listen_port_desc:
        "Port used by the browser userscript to reach the local service. Changing it restarts the service automatically and must match the userscript port.",
    sys_listen_port_invalid: "Port must be between 1 and 65535; corrected automatically",
    sys_logs_title: "Günlükler",
    sys_log_level: "Günlük Seviyesi",
    sys_log_level_desc:
        "Hata ayıklama sırasında daha ayrıntılı çıktı için Debug ayarlayın",
    sys_log_max_size: "Maks. Günlük Boyutu (MB)",
    sys_log_max_size_desc: "Mevcut bu boyutu aştığında yeni dosyaya geç (20–200 MB)",
    sys_log_max_size_capped: "200 MB maksimumla sınırlandırıldı",
    sys_log_max_size_floored: "20 MB minimuma yükseltildi",
    sys_log_max_files: "Maks. Günlük Dosyası",
    sys_log_max_files_desc:
        "Tutulacak döndürülmüş günlük dosyası sayısı (1–14); en eskisi silinir",
    sys_log_max_files_capped: "14 dosya maksimumla sınırlandırıldı",
    sys_log_mask: "Hassas Tokenleri Maskele",
    sys_log_mask_desc: "Günlüklerdeki hassas metni yer tutucularla değiştir",
    sys_cache: "Önbellek",
    sys_cache_size: "Mevcut Önbellek Boyutu",
    sys_cache_size_desc: "Günlükler ve diğer çalışma önbelleğinin kullandığı disk alanı",
    sys_cache_clear: "Önbelleği Temizle",
    sys_cache_clear_desc: "Disk alanı boşaltmak için günlük dosyalarını temizle",
    cache_confirm_title: "Önbelleği Temizle",
    cache_confirm_message:
        "Önbellek temizlenmeden önce servis durdurulmalıdır, aksi takdirde yazılan günlükler tutarsız hale gelebilir. Servisin durdurulduğunu onaylıyor ve devam etmek istiyor musunuz?",
    cache_confirm_ok: "Temizle",
    cache_confirm_cancel: "İptal",
    cache_stop_first: "Önbelleği temizlemeden önce servisi durdurun",
    cache_cleared: "Önbellek temizlendi, {size} serbest bırakıldı",
    sys_general: "Genel",
    sys_about: "Hakkında",
    sys_about_desc: "Sürüm bilgisi ve açık kaynak teşekkürleri",
    sys_download: "İndirme",
    sys_speed_limit: "Hız Sınırı (MiB/s)",
    sys_speed_limit_desc:
        "İndirme ve ön önbellekleme tarafından kullanılan bant genişliğini sınırlar (MiB/s); 0 = sınırsız",
    sys_download_note:
        "Ön önbellekleme ve indirme modu, burada değil tarayıcı kullanıcı scripti komutlarıyla tetiklenir: scriptteki 'oynatırken önbelleğe al' ön önbellekleme, 'yalnızca indir' ise indirme modudur; indirme modu ayrıca medya sunucusu hesabınızın varlık indirmelerine izin vermesini gerektirir",
    sys_trakt: "Trakt.tv Scrobbling",
    sys_trakt_sync_note:
        "Oynatma tamamlandığında izlemeniz otomatik olarak Trakt ile senkronize edilir: yaklaşık %80 veya daha fazlasına ulaşmak bölümü izlendi olarak işaretler, daha azı işaretlenmemiş kalır; medya sunucusunda tamamladığınız aynı sezonun diğer bölümleri de işaretlenir, mevcut olanlar çoğaltılmaz. %80'in altında pozisyonunuz daha sonra devam etmek için kaydedilir ve sonraki bölüm 'İzlemeye Devam Et'te görünür; aynı bölümü tekrar oynatmak yeniden kaydeder — kısa aralığa izin verilip verilmediğini aşağıdaki 'kopyalara izin ver' anahtarı kontrol eder.",
    sys_trakt_dashboard: "Trakt Panosunu Aç",
    sys_trakt_enabled: "Trakt eşitlemesini etkinleştir",
    sys_trakt_enabled_desc: "Kapalıyken izleme verileri Trakt ile eşitlenmez",
    sys_trakt_setup_title: "Kurulum",
    sys_trakt_setup_step1:
        "1. Bir Trakt Client ID girin (yeni PKCE uygulamaları için Client Secret alanını boş bırakın; eski uygulamalar veya uyumlu herkese açık bilgiler için her ikisini de girin) ya da Trakt üzerinde uygulama oluşturun: ",
    sys_trakt_setup_link: "trakt.tv/oauth/applications",
    sys_trakt_setup_step2:
        '2. Uygulamanızı oluştururken "Redirect uri" alanına aşağıdaki adresi girin (gizli anahtarsız PKCE yetkilendirmesi için gereklidir; Client Secret ile cihaz kodu yetkilendirmesinde eşleşmesi gerekmez):',
    sys_trakt_setup_step3:
        '3. Aşağıdaki alanları doldurduktan sonra sağ üstteki "Yetkilendirmeyi Yenile" düğmesine tıklayıp açılan sayfada onaylayın.',
    sys_trakt_setup_copy: "Kopyala",
    sys_trakt_setup_copied: "Yönlendirme URI'si kopyalandı",
    sys_trakt_setup_copy_failed: "Kopyalanamadı — seçip manuel olarak kopyalayın",
    sys_trakt_id: "Client ID",
    sys_trakt_id_desc:
        "trakt.tv'de uygulama oluştururken alınır — devre dışı bırakmak için boş bırakın",
    sys_trakt_id_placeholder: "Trakt'ı devre dışı bırakmak için boş bırakın",
    sys_trakt_secret: "Client Secret",
    sys_trakt_secret_desc:
        "İsteğe bağlı: yeni PKCE uygulamaları için boş bırakın; eski cihaz kodu yetkilendirmesi için doldurun",
    sys_trakt_secret_placeholder: "İsteğe bağlı (PKCE uygulamaları için boş bırakın)",
    sys_trakt_user: "Kullanıcı Adı",
    sys_trakt_user_desc: "Trakt kullanıcı adınız (görünen takma ad değil)",
    sys_trakt_user_placeholder: "örn. your_trakt_user",
    sys_trakt_host: "Ana Bilgisayarı Etkinleştir",
    sys_trakt_host_desc:
        'Virgülle ayrılmış host anahtar kelimeleri, devre dışı için boş bırakın；örn. emby.local, 192.168.1；tüm hostlar için "." girin',
    sys_trakt_host_placeholder: "örn. localhost, 192.168., emby.example.com",
    sys_trakt_dup: "Yeniden İşaretlemeye İzin Ver",
    sys_trakt_dup_desc:
        "Etkin olduğunda her tamamlama aynı bölümü/filmi yeniden işaretler; devre dışı olduğunda kısıtlama ile tekilleştirme uygulanır: aşağıdaki kısıtlama penceresi içinde aynı öğe tekrar tamamlandığında yalnızca bir kez işaretlenir (önceki backfill bölümleri her zaman tekilleştirilir)",
    sys_trakt_dup_throttle: "Yeniden İşaretleme Kısıtlaması (saniye)",
    sys_trakt_dup_throttle_desc:
        "'Yeniden İşaretlemeye İzin Ver' devre dışıyken etkin: aynı öğe bu kadar saniye içinde tekrar tamamlandığında yalnızca bir kez işaretlenir. Minimum 120 s",
    sys_bangumi: "Bangumi.tv Takibi",
    sys_bangumi_sync_note:
        "Oynatma tamamlandığında izlemeniz otomatik olarak Bangumi ile senkronize edilir: ≥ %80'e ulaşmak mevcut bölümü izlendi olarak işaretler, daha azı işaretlenmemiş kalır; medya sunucusunda tamamladığınız aynı sezonun diğer bölümleri de eklenir, mevcut olanlar çoğaltılmaz. İşaretlenecek bir şey yoksa (< %80 ve geçmiş yoksa), eserin durumu yalnızca gerçek oynatma süresi ≥ 20 saniyeyse 'izliyorum' olarak ayarlanır, aksi takdirde yanlışlıkla eklemeyi önlemek için atlanır.",
    sys_bangumi_enabled: "Bangumi eşitlemesini etkinleştir",
    sys_bangumi_enabled_desc: "Kapalıyken izleme verileri Bangumi ile eşitlenmez",
    sys_bangumi_host: "Ana Bilgisayarı Etkinleştir",
    sys_bangumi_host_desc:
        'Virgülle ayrılmış host anahtar kelimeleri, devre dışı için boş bırakın；örn. emby.local, 192.168.1；tüm hostlar için "." girin',
    sys_bangumi_host_placeholder: "örn. localhost, 192.168., emby.example.com",
    sys_bangumi_user: "Kullanıcı Adı / UID",
    sys_bangumi_user_desc: "bgm.tv kullanıcı adı veya bgm.tv/user/123456'daki sayılar",
    sys_bangumi_user_placeholder: "örn. 123456",
    sys_bangumi_token: "Erişim Tokeni",
    sys_bangumi_token_desc:
        "next.bgm.tv/demo/access-token'de oluşturulur — devre dışı bırakmak için boş bırakın",
    sys_bangumi_token_placeholder: "Bangumi'yi devre dışı bırakmak için boş bırakın",
    sys_bangumi_private: "Özel Koleksiyon",
    sys_bangumi_private_desc:
        "Yeni senkronize edilen girişleri genel profilinizden gizle",
    sys_bangumi_genres: "Tür Filtresi",
    sys_bangumi_genres_desc:
        "Dizi türleriyle eşleştirilen regex; yalnızca eşleşen diziler senkronize edilir",
    sys_bangumi_genres_placeholder: "动画|anime",
    sys_bangumi_map: "ID Eşleştirmesi",
    sys_bangumi_map_desc:
        "Bir dizi veya filmi tmdb/imdb/tvdb'den tam Bangumi nesnesine sabitle; en yüksek önceliğe sahip. Üç sezon biçimi: tam sezon (S4), kapalı bölüm aralığı (S5E1~S5E50, yalnızca bölüm 1–50), açık aralık (S5E51++, bölüm 51'den itibaren). Sağdaki E±N yerel bölüm indeksini Bangumi sıralama numarasına kaydırır. Örnekler: tmdb:10000|type:tv|S4 -> bgm:20000|E+59; tmdb:10000|type:tv|S5E1~S5E50 -> bgm:20001; tmdb:10000|type:tv|S5E51++ -> bgm:20002; tmdb:10001|type:movie -> bgm:30000. Tür olmadan sezonden çıkarılır (sezon varlığı TV anlamına gelir, aksi halde film)",
    map_placeholder: "tmdb:10000|type:tv|S4 -> bgm:20000|E+59",
    map_check: "Kontrol Et ve Ekle",
    map_remove: "Kaldır",
    map_copy: "Kopyala",
    map_group_add: "Yeni Grup",
    map_group_name_placeholder: "Grup adı",
    map_group_add_confirm: "Oluştur",
    map_group_delete: "Grubu Sil",
    map_group_delete_confirm:
        '"{name}" grubunu ve tüm eşleştirmelerini silmek istiyor musunuz?',
    map_item_delete_title: "Eşlemeyi Kaldır",
    map_item_delete_confirm: "Bu giriş kaldırılsın mı?\n{entry}",
    map_group_default_label: "Varsayılan",
    map_export: "Dışa Aktar",
    map_export_done: "Eşleştirmeler dışa aktarıldı",
    map_import: "İçe Aktar",
    map_import_prefer: "İçe aktarılanı tercih et (yerel çakışmaların üzerine yaz)",
    map_import_done: "İçe aktarma tamamlandı: {added} eklendi, {replaced} değiştirildi",
    map_import_url: "URL'den İçe Aktar",
    map_import_url_placeholder: "https://example.com/bangumi_map.json",
    map_import_url_confirm: "İçe Aktar",
    cfg_backup_busy: "Yedekleniyor…",
    cfg_importing: "İçe aktarılıyor…",
    bgm_auto_mark_subject_watched: "Otomatik İzlendi İşaretle",
    bgm_auto_mark_subject_watched_desc:
        "Tüm ana bölümler izlendi olarak işaretlendiğinde, girdinin tamamını otomatik olarak izlendi şeklinde işaretler",
    bgm_history_follow_media_server: "Geçmiş Medya Sunucusunu İzler",
    bgm_history_follow_media_server_desc:
        "Bir medya sunucusu sezonu birden çok Bangumi koleksiyonuna karşılık geldiğinde, sunucunun oynatıldı olarak işaretlediği önceki koleksiyonlar da tamamlanır. Kapalıyken yalnızca izlediğiniz bölümün koleksiyonu tamamlanır.",
    bgm_mark_watching: "İzleniyor Olarak İşaretle",
    bgm_mark_watching_desc:
        "Açık: kısmen izlenen bir bölüm eseri izleniyor olarak işaretler. Kapalı: durum yalnızca bir bölüm tamamlandığında güncellenir.",
    map_err_empty: "Eşleştirme girin",
    map_err_format: "Yanlış biçim — 'LHS -> RHS' bekleniyor",
    map_err_provider: "Bilinmeyen sağlayıcı; yalnızca tmdb / imdb / tvdb desteklenir",
    map_err_provider_id: "Yanlış ID (tmdb/tvdb sayısal, imdb tt ile başlar)",
    map_err_type: "type tv veya movie olmalıdır",
    map_err_season: "Yanlış sezon; S4 gibi pozitif tam sayı bekleniyor",
    map_err_ep_range:
        "Geçersiz bölüm aralığı; S5E106~S5E157 (kapalı) veya S5E158++ (açık) kullanın; başlangıç bitiş değerinden büyük olamaz",
    map_err_subject: "Yanlış Bangumi nesne ID'si; pozitif tam sayı bekleniyor",
    map_err_offset: "Yanlış bölüm ofseti; E+59 veya E-3 gibi tam sayı bekleniyor",
    map_err_movie_season: "Filmde sezon veya bölüm ofseti olamaz",
    map_err_duplicate: "Aynı eşleştirme zaten mevcut",
    sync_refresh: "Yetkilendirmeyi Yenile",
    sync_refreshing: "Yenileniyor…",
    sync_authorize_opened: "Yetkilendirme sayfası açıldı — tarayıcıda tamamlayın",
    sync_auth_valid: "Yetkilendirme geçerli",
    sync_start_service_first: "Önce servisi başlatın",
    sync_refresh_confirm_title: "Yetkilendirmeyi Yenile",
    sync_refresh_confirm_message:
        "Yetkilendirmeyi şimdi manuel olarak yenilemek istiyor musunuz? Mevcut token geçersizse tarayıcınızda yetkilendirme sayfası açılacaktır.",
    sync_refresh_confirm_ok: "Yenile",
    sync_test: "Yetkilendirmeyi Test Et",
    sync_test_desc: "Mevcut kimlik bilgilerinin çalışıp çalışmadığını kontrol et",
    sync_testing: "Test ediliyor…",
    sync_test_ok: "Yetkilendirme çalışıyor",
    sync_test_fail:
        "Yetkilendirme başarısız — yapılandırma yanlış olabilir veya henüz yetkilendirilmemiş olabilir. Sağ üst köşedeki 'Yetkilendirmeyi Yenile'ye basın.",
    sync_incomplete: "Yapılandırma eksik — test etmeden önce gerekli alanları doldurun",

    // Config tab
    page_config: "Yapılandırma",
    cfg_file_title: "Yapılandırma Dosyası",
    cfg_backup_title: "Yedek ve Geri Yükleme",
    cfg_backup_now: "Şimdi Yedekle",
    cfg_backup_now_desc: "Mevcut yapılandırmayı zaman damgalı zip yedeğine paketle",
    cfg_backup_done: "Yapılandırma yedeklendi",
    cfg_backup_list: "Yedekler",
    cfg_backup_list_desc: "5 yedeğe kadar tutulur — şu anda {count}",
    cfg_backup_empty: "Henüz yedek yok",
    cfg_view: "Görüntüle",
    cfg_restore: "Geri Yükle",
    cfg_delete: "Sil",
    cfg_import: "Yedeği İçe Aktar",
    cfg_import_desc: "Harici zip dosyasından yapılandırmayı içe aktar ve geri yükle",
    cfg_restore_done: "Yapılandırma geri yüklendi",
    cfg_restore_confirm_title: "Yapılandırmayı Geri Yükle",
    cfg_restore_confirm_message:
        "Mevcut yapılandırmanın üzerine '{name}' yedeğini yazmak istiyor musunuz? Bu işlem geri alınamaz.",
    cfg_import_confirm_title: "Yapılandırmayı İçe Aktar ve Geri Yükle",
    cfg_import_confirm_message:
        "Bu yedeği içe aktarıp mevcut yapılandırmanın üzerine yazmak istiyor musunuz? Bu işlem geri alınamaz.",
    cfg_delete_confirm_title: "Yedeği Sil",
    cfg_delete_confirm_message: "'{name}' yedeğini silmek istiyor musunuz?",
    cfg_reset_title: "Sıfırlama",
    cfg_reset: "Varsayılana Sıfırla",
    cfg_reset_desc: "Tüm ayarları varsayılan değerlere geri yükle",
    cfg_reset_done: "Yapılandırma varsayılana sıfırlandı",
    cfg_reset_confirm_title: "Yapılandırmayı Sıfırla",
    cfg_reset_confirm_message:
        "Varsayılan yapılandırmaya sıfırlamak istiyor musunuz? Mevcut yapılandırmanın üzerine yazılacak — bu işlem geri alınamaz.",
    cfg_update_title: "Güncelleme",
    cfg_update_auto: "Güncellemeleri Otomatik Kontrol Et",
    cfg_update_auto_desc:
        "Başlatmada GitHub'da yeni sürümleri kontrol et ve genel bakışta bir istem göster",
    cfg_update_check: "Şimdi Kontrol Et",
    cfg_update_check_desc: "GitHub'da daha yeni bir sürümü hemen kontrol et",
    cfg_update_checking: "Kontrol ediliyor…",
    cfg_update_check_failed:
        "Güncellemeler kontrol edilemedi. Lütfen daha sonra tekrar deneyin.",
    cfg_update_available: "Yeni sürüm v{version} bulundu",
    cfg_update_latest: "En son sürüme sahipsiniz v{version}",
    cfg_update_current_ver: "Mevcut sürüm",
    cfg_update_latest_ver: "Son sürüm",
    cfg_update_up_to_date: "Güncel",
    cfg_update_install: "İndir ve kur",

    // Update banner
    ov_update_available: "Yeni sürüm v{version} mevcut",
    ov_update_action: "Güncellemeyi kur",
    ov_update_dismiss: "Bu Sürümü Atla",
    ov_update_downloading: "Güncelleme indiriliyor…",
    ov_update_failed: "Güncelleme başarısız",
    ov_update_rate_limited:
        "GitHub istek sınırına ulaşıldı. Daha sonra tekrar deneyin veya ağ düğümünü değiştirin.",
    ov_update_checksum_mismatch:
        "Güncelleme paketi bütünlük doğrulaması başarısız (SHA-256 uyuşmuyor). Kurulum iptal edildi; lütfen tekrar deneyin.",
    ov_update_extracting: "Güncelleme çıkarılıyor…",
    ov_update_installing: "Yeni sürüm yükleniyor…",
    sys_privacy: "Gizlilik",
    sys_no_progress: "İlerleme Raporlamayı Devre Dışı Bırak",
    sys_no_progress_desc: "Oynatma ilerlemesini Emby/Jellyfin sunucusuna bildirme",
    sys_accent: "Vurgu Rengi",
    sys_accent_desc:
        "Arayüz vurgu rengi — düğmeleri, etkin durumları ve simgeleri etkiler",
    sys_accent_auto: "Temayı takip et",
    sys_brand_logo: "Marka alanını göster",
    sys_brand_logo_desc:
        "Sekmelerin üstündeki marka logosunu ve adını gizler; menü otomatik olarak yukarı çıkar",
    sys_brand_name: "Marka Adı",
    sys_brand_name_desc:
        "Yerleşik yerelleştirilmiş marka adını otomatik kullanmak için boş bırakın",
    sys_app_icon: "Özel Simge",
    sys_app_icon_desc:
        "Pencere içindeki marka simgesi için PNG görseli seçin; minimum çözünürlük 512x512",
    sys_app_icon_choose: "Görsel Seç",
    sys_app_icon_reset: "Sıfırla",
    sys_app_icon_saved: "Simge güncellendi",
    sys_app_icon_reset_done: "Varsayılan simge geri yüklendi",
    sys_app_icon_too_small:
        "Görsel çözünürlüğü çok düşük ({size}); en az 512x512 gerekiyor",
    sys_app_icon_invalid: "Geçerli bir PNG görseli seçin",
    sys_ui_style: "Görsel Stil",
    sys_ui_style_desc: "Yerleşik düz koyu renk paletlerinden seçin",
    sys_ui_style_classic: "Obsidian",
    sys_ui_style_charcoal: "Charcoal",
    sys_ui_style_slate: "Slate",
    sys_accent_nav: "Kenar Çubuğunda Vurgu Rengi",
    sys_accent_nav_desc:
        "Etkin kenar çubuğu öğesini nötr arka plan yerine vurgu rengiyle öne çıkarır",
    sys_material_opacity: "Malzeme Yoğunluğu",
    sys_material_opacity_desc:
        "0% pencere tabanına karışır; 100% en dolu panel malzemesini gösterir",
    sys_live_backdrop: "Canlı Arka Plan Bulanıklığı",
    sys_live_backdrop_desc:
        "Kapalıyken kaydırmayı kararlı tutmak için statik malzeme kullanılır; açıkken pencerenin arkasındaki içerik gerçekten bulanıklaştırılır ve daha yüksek performans gerekir",
    sys_material_blur: "Arka Plan Bulanıklığı",
    sys_material_blur_desc:
        "Malzemenin bulanıklık yarıçapını ayarlar; yüksek değerler alttaki içeriği daha çok bulanıklaştırır",
    sys_center_nav: "Kenar Çubuğunu Ortala",
    sys_center_nav_desc: "Kenar çubuğu sekmelerini grup olarak dikey ortala",

    // Log levels
    log_error: "Error — yalnızca arızalar",
    log_warn: "Warn — anormal durumlar",
    log_info: "Info — normal, günlük işlemler",
    log_debug: "Debug — hata ayıklama",
    log_trace: "Trace — tam ayrıntı",

    // Logs page
    page_logs: "Günlükler",
    logs_app: "Uygulama Günlüğü",
    logs_mpv: "mpv Günlüğü",
    logs_filter: "Filtrele…",
    logs_clear: "Temizle",
    logs_clear_confirm: "Emin misiniz?",
    logs_clearing: "Temizleniyor…",
    logs_bottom: "↓ Alta Git",
    logs_empty: "Günlük çıktısı bekleniyor…",
    logs_no_mpv: "mpv günlüğü bulunamadı — yüklemek için 'mpv Günlüğü Seç'e tıklayın",
    logs_lines: "satır",
    logs_loading_older: "Eski günlükler yükleniyor…",
    logs_scroll_older: "Eski günlükleri yüklemek için yukarı kaydırın",
    logs_open_folder: "Günlük Klasörünü Aç",
    logs_pick_mpv: "mpv Günlüğü Seç",
    logs_reset_mpv: "Varsayılana Sıfırla",
    logs_reset_mpv_title: "Günlük klasöründeki varsayılan mpv günlüğüne geri dön",
    logs_anon: "Anonim",
    logs_anon_title:
        "Cihaz ID'lerini, tokenleri, IP'leri, kullanıcı ID'lerini, ana bilgisayar URL'lerini ve Bangumi / Trakt kullanıcı adlarını yalnızca görünümde gizler, ekran görüntüsü paylaşmak için kullanışlıdır; günlük dosyası değişmez — dosya sansürü 'Hassas Metin' anahtarına göre devam eder",

    // About modal
    about_thanks: "Teşekkürler",
    about_thanks_desc: "sonsuz ilham için",
    about_version_label: "Sürüm",

    // Autostart toasts
    autostart_on: "Oturum açmada başlatma etkinleştirildi",
    autostart_off: "Oturum açmada başlatma devre dışı bırakıldı",

    // Font size options
    font_12: "12px (kompakt)",
    font_13: "13px (varsayılan)",
    font_14: "14px (rahat)",
    font_15: "15px (büyük)",
    font_16: "16px (çok büyük)",

    // Download
    page_download: "İndirmeler",
    dl_folder: "İndirme Klasörü",
    dl_folder_desc: "Sistem varsayılanı için boş bırakın",
    dl_browse: "Gözat…",
    dl_placeholder: "",
    dl_path_error: "Yol mevcut değil, lütfen girişi kontrol edin",

    // Bangumi duplicate throttle
    sys_bangumi_dup: "Tekrar işaretlemeye izin ver",
    sys_bangumi_dup_desc:
        "Açıkken, her izleme tamamlandığında aynı bölüm/filmi yeniden işaretler; kapalıyken kısıtlamalı yineleme kaldırma etkinleşir: aynı öğe aşağıda belirlenen kısıtlama penceresi içinde yalnızca bir kez işaretlenir",
    sys_bangumi_dup_throttle: "Tekrar işaretleme kısıtlama süresi (saniye)",
    sys_bangumi_dup_throttle_desc:
        "Tekrar işaretlemeye izin ver kapalıyken etkin: aynı öğe bu saniye sayısı içinde en fazla bir kez kaydedilir; en az 120 saniye",

    // TMDB
    sys_tmdb: "TMDB Entegrasyonu",
    sys_tmdb_key: "API Anahtarı",
    sys_tmdb_key_desc:
        "Senkronizasyon sırasında medya sunucusunda eksik olan meta verileri almak için kullanılan TMDB API Anahtarı.",
    sys_tmdb_api_link: "API anahtarı oluştur",
    sys_tmdb_key_placeholder: "",
};
