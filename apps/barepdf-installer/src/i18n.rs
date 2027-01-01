#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallerLanguage {
    Turkish,
    English,
    Spanish,
}

impl InstallerLanguage {
    #[must_use]
    pub fn from_lang_tag(tag: &str) -> Self {
        let lower = tag.trim().to_ascii_lowercase();
        if lower.starts_with("tr") {
            Self::Turkish
        } else if lower.starts_with("es") {
            Self::Spanish
        } else {
            Self::English
        }
    }

    #[must_use]
    pub fn from_windows_lcid(lang_id: u16) -> Self {
        // Primary language ID sits in the lower 10 bits of LANGID.
        let primary = lang_id & 0x03ff;
        match primary {
            0x1f => Self::Turkish,
            0x0a => Self::Spanish,
            _ => Self::English,
        }
    }

    #[must_use]
    pub fn detect_system() -> Self {
        #[cfg(windows)]
        {
            // Safety: Win32 GetUserDefaultUILanguage takes no pointers and cannot fail dangerously.
            let lang_id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
            Self::from_windows_lcid(lang_id)
        }
        #[cfg(not(windows))]
        {
            for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
                if let Ok(value) = std::env::var(key) {
                    if !value.is_empty() {
                        return Self::from_lang_tag(&value);
                    }
                }
            }
            Self::English
        }
    }

    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Turkish => "TR",
            Self::English => "EN",
            Self::Spanish => "ES",
        }
    }

    #[must_use]
    pub const fn next_toggle(self) -> Self {
        match self {
            Self::Turkish => Self::English,
            Self::English => Self::Turkish,
            Self::Spanish => Self::English,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct InstallerCopy {
    pub window_title: &'static str,
    pub step_welcome: &'static str,
    pub step_preferences: &'static str,
    pub step_install: &'static str,
    pub step_done: &'static str,
    pub upgrade_badge: &'static str,
    pub welcome_title: &'static str,
    pub welcome_body: &'static str,
    pub welcome_meta: &'static str,
    pub upgrade_title: &'static str,
    pub upgrade_body: &'static str,
    pub upgrade_cta: &'static str,
    pub btn_start: &'static str,
    pub btn_back: &'static str,
    pub btn_install: &'static str,
    pub btn_retry: &'static str,
    pub btn_close: &'static str,
    pub btn_finish: &'static str,
    pub prefs_title: &'static str,
    pub prefs_subtitle: &'static str,
    pub prefs_dir_label: &'static str,
    pub prefs_desktop_icon: &'static str,
    pub prefs_desktop_hint: &'static str,
    pub prefs_default_reader: &'static str,
    pub prefs_default_hint: &'static str,
    pub install_title: &'static str,
    pub install_status_preparing: &'static str,
    pub install_status_copying: &'static str,
    pub install_status_registering: &'static str,
    pub install_status_finishing: &'static str,
    pub story_titles: [&'static str; 3],
    pub story_bodies: [&'static str; 3],
    pub error_title: &'static str,
    pub error_payload_missing: &'static str,
    pub error_exit_prefix: &'static str,
    pub error_spawn_prefix: &'static str,
    pub done_title: &'static str,
    pub done_body: &'static str,
    pub done_launch_label: &'static str,
    pub done_default_note: &'static str,
    pub done_upgrade_title: &'static str,
    pub done_upgrade_body: &'static str,
}

const TR_COPY: InstallerCopy = InstallerCopy {
    window_title: "BarePDF Kurulum",
    step_welcome: "Giriş",
    step_preferences: "Tercihler",
    step_install: "Kurulum",
    step_done: "Tamamlandı",
    upgrade_badge: "Güncelleme algılandı",
    welcome_title: "Sessiz, hızlı bir PDF masası.",
    welcome_body: "BarePDF belgelerini bilgisayarına yüklemeden, hesap istemeden ve ağa bağlanmadan açar. Kurulum birkaç saniye sürer ve yalnızca senin kullanıcı hesabına yazılır.",
    welcome_meta: "Çevrimdışı çalışır · Düşük bellek kullanımı · Windows x64",
    upgrade_title: "Mevcut kurulum güncellenecek.",
    upgrade_body: "Bilgisayarında bir BarePDF kurulumu bulundu. Ayarların korunur, eski kurulum artıkları temizlenir ve yeni sürüm aynı dizine kurulur.",
    upgrade_cta: "Güncelle",
    btn_start: "Başla",
    btn_back: "Geri",
    btn_install: "Kur",
    btn_retry: "Tekrar dene",
    btn_close: "Kapat",
    btn_finish: "Bitir",
    prefs_title: "Kurulum tercihleri",
    prefs_subtitle: "Nasıl kurulacağını ve ilk açılışta ne olacağını seç.",
    prefs_dir_label: "Kurulum klasörü",
    prefs_desktop_icon: "Masaüstü kısayolu ekle",
    prefs_desktop_hint: "BarePDF'e masaüstünden doğrudan ulaş.",
    prefs_default_reader: "Varsayılan PDF okuyucu ayarlarını aç",
    prefs_default_hint: "Windows, seçimi Varsayılan Uygulamalar penceresinde onaylamanı ister.",
    install_title: "BarePDF kuruluyor",
    install_status_preparing: "Kurulum motoru hazırlanıyor...",
    install_status_copying: "Uygulama dosyaları yerleştiriliyor...",
    install_status_registering: "Dosya ilişkileri ve önizleme modülü güncelleniyor...",
    install_status_finishing: "Eski kaldırma kayıtları kontrol ediliyor...",
    story_titles: [
        "Belgelerin sende kalır",
        "Hafif ve kararlı motor",
        "Uzun okumaya uygun rahatlık",
    ],
    story_bodies: [
        "BarePDF açtığın dosyaları dışarı göndermez. Güncelleme denetimi bile sen açana kadar kapalı durur.",
        "PDFium ve Rust üzerine kurulduğu için büyük belgelerde bellek sınırını koruyup hızlı sayfa çevirir.",
        "Aydınlık, koyu, sepya ve gece temalarıyla gözü yormaz. Klavye kısayolları elinin altındadır.",
    ],
    error_title: "Kurulum tamamlanamadı",
    error_payload_missing: "Kurulum paketi (Inno Setup motoru) bu çalıştırılabilir dosyanın yanında bulunamadı. BarePDF paketini yeniden indirip tekrar dene.",
    error_exit_prefix: "Kurulum motoru şu çıkış koduyla durdu:",
    error_spawn_prefix: "Kurulum motoru başlatılamadı:",
    done_title: "BarePDF hazır",
    done_body: "Kurulum bitti. Artık PDF dosyalarını yerel ve sakin bir arayüzde açabilirsin.",
    done_launch_label: "BarePDF'i şimdi başlat",
    done_default_note: "Bitir'e bastığında Windows Varsayılan Uygulamalar ayarları açılacak.",
    done_upgrade_title: "Güncelleme tamamlandı",
    done_upgrade_body: "BarePDF yeni sürüme geçirildi ve önceki tercihlerin korundu.",
};

const EN_COPY: InstallerCopy = InstallerCopy {
    window_title: "BarePDF Setup",
    step_welcome: "Welcome",
    step_preferences: "Preferences",
    step_install: "Installing",
    step_done: "Done",
    upgrade_badge: "Existing install found",
    welcome_title: "A quiet, fast desk for PDFs.",
    welcome_body: "BarePDF opens documents locally without accounts or background network calls. Setup takes a few seconds and installs for your Windows user account only.",
    welcome_meta: "Offline-first · Memory-bounded · Windows x64",
    upgrade_title: "Ready to update BarePDF.",
    upgrade_body: "An existing BarePDF installation was detected. Your preferences stay intact, stale uninstaller files are cleaned up, and the new version replaces the old one in place.",
    upgrade_cta: "Update now",
    btn_start: "Get started",
    btn_back: "Back",
    btn_install: "Install",
    btn_retry: "Retry",
    btn_close: "Close",
    btn_finish: "Finish",
    prefs_title: "Install preferences",
    prefs_subtitle: "Choose shortcuts and default-app behavior before setup runs.",
    prefs_dir_label: "Install folder",
    prefs_desktop_icon: "Add desktop shortcut",
    prefs_desktop_hint: "Keep BarePDF one click away on your desktop.",
    prefs_default_reader: "Open Windows Default Apps after setup",
    prefs_default_hint: "Windows asks you to confirm your default PDF reader inside Settings.",
    install_title: "Installing BarePDF",
    install_status_preparing: "Preparing installer engine...",
    install_status_copying: "Copying application files...",
    install_status_registering: "Registering PDF associations and thumbnail handler...",
    install_status_finishing: "Checking uninstaller entries...",
    story_titles: [
        "Your files stay local",
        "Fast, memory-bounded engine",
        "Built for long reading sessions",
    ],
    story_bodies: [
        "Documents never leave your machine. Even update checks stay off until you opt in.",
        "Built with Rust and PDFium so large documents turn pages smoothly without runaway memory use.",
        "Switch between light, dark, sepia, and midnight themes with keyboard shortcuts ready to go.",
    ],
    error_title: "Setup could not finish",
    error_payload_missing: "The Inno Setup engine payload was not found next to this installer. Re-download the complete BarePDF package and try again.",
    error_exit_prefix: "The setup engine exited with code:",
    error_spawn_prefix: "Could not start the setup engine:",
    done_title: "BarePDF is ready",
    done_body: "Installation finished. You can now open PDF documents offline in a calm workspace.",
    done_launch_label: "Launch BarePDF now",
    done_default_note: "Windows Default Apps settings will open when you click Finish.",
    done_upgrade_title: "Update complete",
    done_upgrade_body: "BarePDF has been updated in place and your existing preferences were kept.",
};

// Placeholder table structured for straightforward Spanish completion.
// Kept intentionally accurate and concise for immediate ES fallback support.
const ES_COPY: InstallerCopy = InstallerCopy {
    window_title: "Instalación de BarePDF",
    step_welcome: "Inicio",
    step_preferences: "Preferencias",
    step_install: "Instalando",
    step_done: "Listo",
    upgrade_badge: "Instalación detectada",
    welcome_title: "Un espacio sereno para leer PDF.",
    welcome_body: "BarePDF abre tus documentos de forma local, sin cuentas ni tráfico de red en segundo plano. La instalación tarda unos segundos y solo se aplica a tu usuario.",
    welcome_meta: "Sin conexión · Memoria acotada · Windows x64",
    upgrade_title: "Listo para actualizar BarePDF.",
    upgrade_body: "Se encontró una instalación existente. Tus preferencias se conservan y los restos de desinstaladores antiguos se limpian automáticamente.",
    upgrade_cta: "Actualizar",
    btn_start: "Comenzar",
    btn_back: "Atrás",
    btn_install: "Instalar",
    btn_retry: "Reintentar",
    btn_close: "Cerrar",
    btn_finish: "Finalizar",
    prefs_title: "Preferencias de instalación",
    prefs_subtitle: "Elige los accesos directos y el comportamiento de lector predeterminado.",
    prefs_dir_label: "Carpeta de instalación",
    prefs_desktop_icon: "Crear acceso directo en el escritorio",
    prefs_desktop_hint: "Abre BarePDF directamente desde el escritorio.",
    prefs_default_reader: "Abrir Aplicaciones predeterminadas al finalizar",
    prefs_default_hint: "Windows solicita confirmar el lector PDF predeterminado en Configuración.",
    install_title: "Instalando BarePDF",
    install_status_preparing: "Preparando el motor de instalación...",
    install_status_copying: "Copiando los archivos de la aplicación...",
    install_status_registering: "Registrando asociaciones PDF y miniaturas...",
    install_status_finishing: "Revisando registros de desinstalación...",
    story_titles: [
        "Tus archivos no salen del equipo",
        "Motor rápido y ligero",
        "Pensado para leer con calma",
    ],
    story_bodies: [
        "Los documentos se abren localmente. Incluso las comprobaciones de actualización permanecen desactivadas hasta que las actives.",
        "Desarrollado con Rust y PDFium para mantener bajo el uso de memoria en documentos grandes.",
        "Temas claro, oscuro, sepia y medianoche con atajos de teclado siempre listos.",
    ],
    error_title: "No se pudo completar la instalación",
    error_payload_missing: "No se encontró el paquete del motor Inno Setup junto a este instalador. Descarga de nuevo el paquete completo e inténtalo otra vez.",
    error_exit_prefix: "El motor de instalación terminó con el código:",
    error_spawn_prefix: "No se pudo iniciar el motor de instalación:",
    done_title: "BarePDF está listo",
    done_body: "La instalación terminó. Ya puedes abrir archivos PDF sin conexión.",
    done_launch_label: "Abrir BarePDF ahora",
    done_default_note: "Se abrirá Configuración de Aplicaciones predeterminadas al finalizar.",
    done_upgrade_title: "Actualización completada",
    done_upgrade_body: "BarePDF se actualizó correctamente manteniendo tus preferencias.",
};

#[must_use]
pub const fn copy_for(lang: InstallerLanguage) -> &'static InstallerCopy {
    match lang {
        InstallerLanguage::Turkish => &TR_COPY,
        InstallerLanguage::English => &EN_COPY,
        InstallerLanguage::Spanish => &ES_COPY,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_language_tags_and_lcids() {
        assert_eq!(
            InstallerLanguage::from_lang_tag("tr-TR"),
            InstallerLanguage::Turkish
        );
        assert_eq!(
            InstallerLanguage::from_lang_tag("tr_TR.UTF-8"),
            InstallerLanguage::Turkish
        );
        assert_eq!(
            InstallerLanguage::from_lang_tag("es-ES"),
            InstallerLanguage::Spanish
        );
        assert_eq!(
            InstallerLanguage::from_lang_tag("en-US"),
            InstallerLanguage::English
        );
        assert_eq!(
            InstallerLanguage::from_lang_tag("de-DE"),
            InstallerLanguage::English
        );
        assert_eq!(
            InstallerLanguage::from_windows_lcid(0x041f),
            InstallerLanguage::Turkish
        );
        assert_eq!(
            InstallerLanguage::from_windows_lcid(0x0c0a),
            InstallerLanguage::Spanish
        );
        assert_eq!(
            InstallerLanguage::from_windows_lcid(0x0409),
            InstallerLanguage::English
        );
    }

    #[test]
    fn all_languages_have_non_empty_core_copy() {
        for lang in [
            InstallerLanguage::Turkish,
            InstallerLanguage::English,
            InstallerLanguage::Spanish,
        ] {
            let copy = copy_for(lang);
            assert!(!copy.window_title.is_empty());
            assert!(!copy.welcome_title.is_empty());
            assert!(!copy.upgrade_cta.is_empty());
            assert!(!copy.error_payload_missing.is_empty());
            assert!(copy.story_titles.iter().all(|s| !s.is_empty()));
            assert!(copy.story_bodies.iter().all(|s| !s.is_empty()));
        }
    }
}
