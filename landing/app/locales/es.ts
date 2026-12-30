export default {
    app: {
        title: 'EVB Viewer',
        description:
            'Herramientas sin conexión para limpiar escaneos sin procesar y archivos DjVu, hacer OCR, añadir anotaciones y exportar PDF en el navegador y en macOS, Windows, Linux y Android. Gratis y con licencia MIT.',
    },
    header: {
        nav: {
            home: 'Inicio',
            features: 'Funciones',
            docs: 'Documentación',
        },
        github: 'GitHub',
    },
    colorMode: {
        switchToDark: 'Cambiar a modo oscuro',
        switchToLight: 'Cambiar a modo claro',
    },
    footer: {
        copyright: 'Copyright © 2026 {author}',
        author: 'Eugene Barsky',
        docs: 'Documentación',
        features: 'Funciones',
        viewSource: 'Ver código fuente',
        privacy: 'Privacidad',
        license: 'Licencia MIT',
        linksLabel: 'Enlaces del sitio',
        sentryAcknowledgement: {
            message: 'Gracias a Sentry por apoyar a EVB Viewer a través de su programa de código abierto.',
            linkLabel: 'Más información sobre Sentry para código abierto',
        },
    },
    tutorials: {
        computer: 'Ordenador',
        phone: 'Navegador móvil',
        android: 'Aplicación para Android',
        mac: 'Aplicación para Mac',
        browser: 'Navegador',
        written: 'Guía escrita',
        silent: 'Vídeo sin sonido',
        english: 'El vídeo muestra la interfaz en inglés.',
        progress: 'Paso {current} de {count}',
        steps: 'Instrucciones',
        enlarged: 'Detalle ampliado',
        previous: 'Paso anterior',
        next: 'Paso siguiente',
        replay: 'Repetir paso',
        speed: 'Velocidad',
        expand: 'Ampliar la guía',
        collapse: 'Reducir la guía',
        unavailable: 'Todavía no hay una guía para esta interfaz. Elige otra opción.',
        failed: 'Vídeo no disponible. Sigue las instrucciones de abajo.',
        related: 'Guía relacionada',
        layout: 'Interfaz',
        original: 'En el vídeo',
        wide: 'En una barra de herramientas ancha, pulsa las tijeras.',
        title: 'Tutoriales',
        overview: 'Vídeos breves e instrucciones paso a paso para EVB Viewer.',
        copy: 'Copiar enlace',
        copied: 'Enlace copiado',
        manualCopy: 'Copia este enlace manualmente:',
        search: 'Buscar un tutorial',
        empty: 'Sin resultados. Prueba con otra palabra.',
        reset: 'Ver todos los tutoriales',
        pages: 'Organizar páginas',
        reading: 'Leer y navegar',
        scans: 'Limpiar escaneos y reconocer texto',
        share: 'Anotar y compartir',
        files: 'Convertir y reparar archivos',
        extractPages: {
            title: 'Seleccionar y extraer páginas de un PDF',
        },
    },
    home: {
        seo: {
            title: 'Aplicación web de EVB Viewer y descargas de escritorio',
            description:
                'Usa EVB Viewer en la web o descárgalo para Android, macOS, Windows o Linux. Abre documentos escaneados, aplica OCR y guarda PDF con texto buscable.',
            ogTitle: 'EVB Viewer para trabajo documental en web y escritorio',
        },
        hero: {
            lede: 'EVB Viewer limpia escaneos sin procesar y archivos DjVu, reconoce su texto y guarda PDF con búsqueda y anotaciones. Funciona sin conexión en macOS, Windows y Linux, y es gratuito con licencia MIT.',
            title: 'Convierte escaneos sin procesar en PDF buscables',
            iosWebApp: 'En iPhone o iPad, usa la aplicación web.',
            legacyWindowsWebApp: 'En Windows 7, 8 u 8.1, usa la aplicación web en Firefox 115 ESR.',
            downloadFor: 'Descargar para {platform}',
            downloadInstaller: 'Descargar {installerLabel}',
            browseInstallers: 'Ver todos los instaladores',
            chromeExtension: 'Extensión de Chrome',
            openInBrowser: 'Usar en el navegador',
        },
        film: {
            ariaLabel: 'Tras reconocer el texto alemán del libro de 1880, EVB Viewer encuentra dos menciones de «Edessa».',
            play: 'Reproducir la grabación',
            pause: 'Pausar la grabación',
            position: 'Posición de la grabación',
            caption: 'Limpiamos las páginas escaneadas de un libro de 1880, reconocemos el texto en alemán y buscamos «Edessa».',
        },
        installers: {
            loading: 'Cargando enlaces de la versión más reciente...',
            error: 'No se pudieron cargar los artefactos de la versión en este momento.',
            retry: 'Reintentar',
            stableRelease: 'Versión estable en GitHub',
            nightly: {
                title: 'Descargas Nightly',
                hint: 'Las versiones de prueba pueden contener errores. Para el uso diario, elige la descarga normal de arriba.',
                androidHint: 'En Android, para volver a instalar la versión estable, esta debe ser más reciente que la Nightly instalada.',
                all: 'Todas las descargas y notas de la versión Nightly en GitHub',
            },
            noArtifacts: 'No se encontraron artefactos de instalador en la versión más reciente.',
            recommended: 'Recomendado',
            mirror: 'Espejo',
            store: {
                title: 'Microsoft Store',
                detail: 'Aplicación para Windows firmada por Microsoft',
                meta: 'Actualizaciones automáticas mediante Store',
                ariaLabel: 'Obtener EVB Viewer en Microsoft Store',
            },
            chromeStore: {
                title: 'Chrome Web Store',
                detail: 'Visor de PDF y DjVu para Chrome',
                meta: 'Actualizaciones automáticas mediante Web Store',
                ariaLabel: 'Obtener EVB Viewer en Chrome Web Store',
            },
            packageSize: '{package} · {size}',
            android: {
                verify: 'Instalar y verificar el APK',
                certificate: 'Certificado de firma (SHA-256)',
                copy: 'Copiar',
                copied: 'Copiado',
            },
            platformHint: {
                android: 'Para móviles y tabletas ARM64 con Android 10 o posterior.',
                macos: 'Para Macs con Apple Silicon (chips de la serie M) y macOS 14 o posterior.',
                windows:
                    'Para Windows 10 (versión 1803 o posterior) y Windows 11. La mayoría de los PC Windows usan Intel/AMD 64-bit; elige ARM64 para dispositivos Snapdragon o ARM.',
                linux: 'Paquetes DEB para Ubuntu 22.04, Debian 12 o posteriores y sus derivadas.',
                chrome: 'Sustituye el visor de PDF de Chrome y abre enlaces DjVu directamente en Chrome 128+ y navegadores Chromium.',
                default: 'Elige el build que coincida con tu sistema operativo y procesador.',
            },
            arch: {
                appleSilicon: 'Apple Silicon',
                x64: 'Intel / AMD 64-bit',
                arm64: 'ARM64',
                universal: 'Universal',
            },
            package: {
                deb: 'Paquete DEB',
                dmg: 'Instalador DMG',
                exe: 'Instalador EXE',
            },
            detail: {
                androidArm64: 'Android 10 o posterior · ARM64',
                linuxDeb: 'Paquete Ubuntu/Debian',
                macosArm64: 'Para Macs con chip M',
                windowsArm64: 'Para PC Snapdragon y ARM',
                windowsX64: 'Para la mayoría de PC Intel/AMD',
            },
        },
        features: {
            title: 'Qué hace',
            items: {
                cleanup: {
                    title: 'Limpieza de escaneos',
                    text: 'Endereza, elimina motas, binariza, recorta y separa páginas dobles con un motor nativo, y compara cada página antes y después.',
                },
                ocr: {
                    title: 'Reconocimiento de texto en más de 30 idiomas',
                    text: 'Con el reconocimiento óptico de caracteres (OCR) puedes buscar y copiar texto de las páginas escaneadas.',
                },
                search: {
                    title: 'Búsqueda y navegación',
                    text: 'Busca en el texto reconocido de todas las páginas, salta entre coincidencias y muévete con miniaturas, marcadores, pestañas y vistas divididas.',
                },
                annotate: {
                    title: 'Anotaciones en el archivo',
                    text: 'Resalta, subraya, tacha, dibuja y añade notas. Las anotaciones se guardan en el propio PDF.',
                },
                pages: {
                    title: 'Trabajo con páginas',
                    text: 'Elimina, extrae, reordena, gira y recorta páginas, o combina PDF, archivos DjVu e imágenes en un solo PDF.',
                },
                export: {
                    title: 'Exportación',
                    text: 'Guarda el documento en PDF, las páginas en PNG, JPG o TIFF y el texto en DOCX.',
                },
            },
        },
        audience: {
            title: 'Para quién',
            items: {
                archives: {
                    title: 'Archivos y bibliotecas',
                    text: 'Convierte lotes de escaneos sin procesar en PDF limpios y con búsqueda, listos para catalogar y compartir.',
                },
                scholars: {
                    title: 'Historiadores y filólogos',
                    text: 'Busca en ediciones antiguas en su idioma original y conserva tus notas en la página.',
                },
                students: {
                    title: 'Estudiantes e investigadores',
                    text: 'Reúne fuentes, resalta pasajes y exporta las páginas que citas.',
                },
                personal: {
                    title: 'Bibliotecas personales de escaneos',
                    text: 'Limpia libros escaneados y archivos DjVu en casa, sin conexión y sin subir nada.',
                },
            },
        },
        faq: {
            title: 'Preguntas',
            items: {
                free: {
                    question: '¿Es gratis?',
                    answer: 'Sí. EVB Viewer es gratuito y de código abierto con licencia MIT, sin anuncios, cuentas ni suscripciones.',
                },
                files: {
                    question: '¿Se suben mis documentos a algún sitio?',
                    answer: 'EVB Viewer procesa los archivos en tu dispositivo. Si usas el asistente de IA, este puede enviar contenido del documento al proveedor que elijas.',
                },
                languages: {
                    question: '¿Qué idiomas reconoce el OCR?',
                    answer: 'Más de 30, entre ellos español, inglés, alemán, francés, ruso, griego, hebreo, árabe y siríaco. Cada modelo de idioma se descarga una sola vez, al usarlo por primera vez, y después funciona sin conexión.',
                },
                formats: {
                    question: '¿Qué archivos abre?',
                    answer: 'PDF, DjVu, PNG, JPEG, TIFF, BMP, WebP y GIF. Puedes combinar varios en un solo PDF.',
                },
                browser: {
                    question: '¿Puedo usarlo sin instalar nada?',
                    answer: 'Sí, en {webAppUrl}. La aplicación web abre PDF, archivos DjVu e imágenes locales, hace OCR en los mismos idiomas que la aplicación de escritorio y edita, guarda, combina y optimiza documentos grandes. La limpieza del escaneo abre un nuevo PDF sin modificar el archivo original.',
                },
                chromeExtension: {
                    question: '¿Hay una extensión para Chrome?',
                    answer: 'Sí, en Chrome Web Store. Sustituye el visor de PDF integrado de Chrome y abre enlaces PDF y DjVu directamente en EVB Viewer con búsqueda, anotaciones, edición de páginas, OCR y limpieza de escaneos, manteniéndolo todo localmente en tu navegador. Activa «Permitir acceso a URL de archivo» en los ajustes de la extensión de Chrome para abrir también archivos locales.',
                },
                assistant: {
                    question: '¿Usa IA?',
                    answer: 'EVB Assistant es opcional y está desactivado por defecto. Si lo activas, usa tu propia cuenta de Codex, Claude o Pi y puede exponer un servidor MCP local; la limpieza de escaneos, el OCR, la búsqueda y la exportación nunca lo usan.',
                },
            },
        },
        entryPoints: {
            heading: '¿Qué versión elegir?',
            description:
                'Empieza en la app web para archivos locales rápidos, añade la extensión de Chrome para abrir enlaces PDF y DjVu directamente en Chrome, o instala la app de escritorio para integración nativa con el sistema y flujos más pesados.',
            web: {
                title: 'App web',
                description:
                    'Ideal para abrir PDF locales, archivos DjVu e imágenes comunes de inmediato y luego revisar, marcar y exportar sin instalar nada.',
                point1: 'Abre archivos PDF y DjVu e imágenes',
                point2: 'Sin instalaciones ni actualizaciones manuales',
                point3: 'Limpia documentos escaneados, reconoce el texto y edita las páginas',
            },
            chromeExtension: {
                title: 'Extensión de Chrome',
                description: 'Ideal cuando abres enlaces PDF y DjVu en Chrome y quieres que EVB Viewer sustituya al visor integrado.',
                point1: 'Sustituye el visor de PDF de Chrome y abre enlaces DjVu',
                point2: 'Ejecuta búsqueda, anotaciones, edición de páginas, OCR y limpieza de escaneos localmente',
                point3: 'Acceso opcional a archivos locales y modo incógnito en los ajustes de Chrome',
            },
            desktop: {
                title: 'App de escritorio',
                description:
                    'Prueba la aplicación de escritorio si trabajas con archivos grandes o necesitas combinar muchos documentos en un solo PDF.',
                point1: 'Limpieza de escaneos antes del OCR',
                point2: 'Trabajos mayores de combinación y exportación',
                point3: 'Diálogos nativos de escritorio e integración con el sistema',
            },
        },
        explore: {
            heading: 'Explora el producto en contexto',
            description:
                'Usa las páginas detalladas para orientarte sobre funciones de navegador frente a escritorio y consultar una guía práctica de usuario.',
        },
    },
    features: {
        seo: {
            title: 'Funciones de EVB Viewer para navegador y escritorio',
            ogTitle: 'Vista general de funciones de EVB Viewer',
            ogDescription:
                'Limpia páginas escaneadas, reconoce el texto y edita PDF. Compara las funciones del navegador y de la aplicación de escritorio.',
        },
        hero: {
            badge: 'Limpieza nativa de escaneos y OCR',
            title: 'Limpia escaneos sin procesar, luego busca y anota el PDF',
            subtitle:
                'Endereza las páginas, elimina manchas y separa las páginas dobles. El reconocimiento de texto admite más de 30 idiomas tanto en el navegador como en la aplicación de escritorio.',
        },
        capabilities: {
            heading: 'Capacidades principales del espacio de trabajo',
            description:
                'Lee, revisa, anota, reorganiza y exporta documentos en un solo espacio de trabajo, y luego elige el entorno que encaja con la tarea.',
        },
        cards: {
            pdfDjvu: {
                title: 'PDF, imágenes y DjVu donde encajan',
                description:
                    'Los flujos del navegador abren PDF locales, archivos DjVu e imágenes comunes. La app de escritorio evita los límites de memoria del navegador en trabajos más pesados.',
            },
            ocr: {
                title: 'Buscar texto en un documento escaneado',
                description: 'El texto se reconoce en tu dispositivo. Guarda el PDF para poder buscar palabras cuando vuelvas a abrirlo.',
            },
            annotations: {
                title: 'Herramientas de anotación profundas',
                description: 'Resalta, subraya, tacha, dibuja, coloca notas y conserva el trabajo de revisión dentro del archivo.',
            },
            pages: {
                title: 'Operaciones de páginas',
                description:
                    'Elimina, extrae, reordena, gira, recorta y captura páginas. Las combinaciones en navegador están limitadas por memoria; escritorio es mejor para lotes grandes.',
            },
            workspace: {
                title: 'Gestión del espacio de trabajo',
                description:
                    'Usa pestañas, diseños divididos, marcadores, búsqueda y paneles laterales enfocados en lugar de saltar entre herramientas.',
            },
            exports: {
                title: 'Múltiples destinos de exportación',
                description:
                    'Exporta a PDF, PNG, JPG, TIFF y DOCX desde el mismo espacio de trabajo que gestionó la revisión y las ediciones.',
            },
        },
        workflow: {
            heading: 'Cómo encaja el producto en el trabajo real',
            description:
                'Una sesión típica de EVB Viewer empieza con trabajo rápido en el navegador y pasa al escritorio para trabajos más grandes.',
            load: {
                title: 'Empieza en el navegador',
                body: 'Abre un PDF local, un archivo DjVu o una imagen de inmediato cuando una instalación retrasaría la tarea.',
            },
            review: {
                title: 'Revisa y anota',
                body: 'Busca, comenta, resalta, compara y reorganiza páginas sin salir del espacio de trabajo.',
            },
            edit: {
                title: 'Usa la app de escritorio para trabajos grandes',
                body: 'Instala la app de escritorio para la integración nativa con el sistema y trabajos mayores de combinación/exportación.',
            },
            export: {
                title: 'Exporta el resultado',
                body: 'Guarda el resultado en el formato que necesita el flujo de trabajo en lugar de reconstruir el documento en otro sitio.',
            },
        },
        platforms: {
            heading: 'Requisitos del sistema',
            description: 'Consulta qué versión funciona en tu dispositivo y cómo instalarla.',
            colOs: 'Plataforma',
            colArch: 'Requisitos',
            colInstallers: 'Instalación',
            web: 'App web',
            webArch: 'Chrome o Edge 128+, Firefox 115+, Safari 17.4+',
            webInstallers: 'Sin instalación',
            unsupportedNote:
                'La aplicación de escritorio no funciona en Windows 7, 8 u 8.1 ni en los Mac con Intel. En Windows 7, 8 y 8.1, usa la aplicación web en Firefox 115 ESR. En navegadores sin acceso al sistema de archivos, como Firefox y Safari, al guardar se descarga una copia.',
            chrome: 'Chrome',
            chromeExtension: 'Extensión de Chrome',
            chromeArch: 'Chrome 128+ y navegadores Chromium',
            chromeInstallers: 'Chrome Web Store',
            macOs: 'macOS',
            macArch: 'macOS 14 o posterior, Apple Silicon',
            macInstallers: 'DMG firmado, actualizaciones en la aplicación',
            windows: 'Windows',
            winArch: 'Windows 10 (versión 1803 o posterior) o Windows 11, x64 o ARM64',
            winInstallers: 'Instalador NSIS EXE, actualizaciones en la aplicación',
            linux: 'Linux',
            linuxArch: 'glibc 2.35 o posterior (Ubuntu 22.04, Debian 12 o posteriores), x64 o ARM64',
            android: 'Android',
            androidArch: 'Android 10 o posterior, ARM64',
            androidInstallers: 'APK firmado, actualizaciones en la aplicación',
            linuxInstallers: 'DEB, actualizaciones en la aplicación en instalaciones compatibles',
        },
    },
    docs: {
        seo: {
            title: 'Documentación de EVB Viewer para flujos en navegador y escritorio',
            ogTitle: 'Guía de usuario de EVB Viewer',
            ogDescription:
                'Aprende a abrir archivos, limpiar páginas escaneadas y reconocer texto en el navegador o en la aplicación de escritorio.',
        },
        hero: {
            title: 'Guías para la app del navegador y la de escritorio',
            subtitle:
                'Empieza con la app web para trabajo rápido con PDF, DjVu e imágenes locales, OCR incluido, y luego pasa a la app de escritorio para la integración nativa con el sistema o trabajos mayores de combinación/exportación.',
        },
        guideCardAction: 'Ir a la sección',
        browserQuickstart: {
            heading: 'Inicio rápido en navegador',
            intro: 'Usa la app web cuando el trabajo comienza con un PDF local, un archivo DjVu o una imagen común y quieres avanzar de inmediato.',
            li1: 'Abre un PDF, archivo DjVu o imagen compatible directamente en el espacio de trabajo del navegador.',
            li2: 'Usa búsqueda, notas, resaltados, reordenación de páginas, recorte, OCR y exportación sin instalar la app de escritorio. Reserva los lotes de combinación muy grandes para escritorio.',
            li3: 'Los flujos del navegador son mejores para archivos ligeros, ciclos rápidos de revisión y lotes de combinación limitados.',
            li4: 'El OCR en el navegador lee los mismos idiomas que la app de escritorio. Puedes limpiar los escaneos en el navegador antes del OCR.',
        },
        chromeExtension: {
            heading: 'Extensión de Chrome',
            intro: 'Instala EVB Viewer desde Chrome Web Store para sustituir el visor de PDF integrado de Chrome y abrir enlaces PDF y DjVu directamente en el espacio de trabajo de EVB Viewer.',
            li1: 'Abre enlaces web a archivos PDF y DjVu en EVB Viewer manteniendo la dirección del documento en la barra de URL de Chrome.',
            li2: 'Ejecuta búsqueda, anotaciones, edición de páginas, OCR, limpieza de escaneos y conversión de DjVu a PDF localmente en el almacenamiento de la extensión.',
            li3: 'Usa «Abrir en Chrome» mientras se carga un archivo para devolver la pestaña a Chrome, o guarda una copia en tu carpeta de descargas desde la barra de estado.',
            li4: 'Para abrir archivos locales desde el disco, abre {extensionsUrl}, entra en los detalles de EVB Viewer y activa {allowFileUrls}. Activa {allowIncognito} para usarla en ventanas de incógnito.',
            allowFileUrlsLabel: 'Permitir acceso a URL de archivo',
            allowIncognitoLabel: 'Permitir en incógnito',
            action: 'Instalar desde Chrome Web Store',
        },
        bookmarks: {
            title: 'En esta página',
            browserQuickstart: 'Inicio rápido en navegador',
            chromeExtension: 'Extensión de Chrome',
            workspaceOverview: 'Vista general del espacio de trabajo',
            unsignedInstallation: 'Instalación',
            openAndCombine: 'Abrir y combinar archivos',
            tabsAndSplits: 'Pestañas y editor dividido',
            pagesPanel: 'Panel de páginas y ordenación',
            annotationsNotes: 'Anotaciones y notas',
            ocrExport: 'OCR y exportaciones',
            menusShortcuts: 'Menús y atajos',
            accessibility: 'Lectores de pantalla y acceso por teclado',
            license: 'Licencia',
        },
        workspace: {
            heading: 'Vista general del espacio de trabajo',
            intro: 'Tanto en el navegador como en la aplicación de escritorio puedes abrir archivos PDF y DjVu e imágenes, limpiar las páginas escaneadas y reconocer el texto.',
            li1: 'Arriba: barra de pestañas para abrir, reordenar, dividir y mover pestañas.',
            li2: 'Debajo de las pestañas: barra de herramientas para guardar, imprimir, deshacer/rehacer, zoom, modo selección/mano, anotaciones, Escaneo y OCR, Buscar, Más herramientas y Configuración.',
            li3: 'Centro: visor de documentos con diseños de página única o enfrentadas. En escritorio, Ver → Ocultar los márgenes oculta los márgenes blancos anchos mientras lees sin modificar el archivo.',
            li4: 'Barra lateral izquierda: paneles de anotaciones, páginas, marcadores y búsqueda. En escritorio, los PDF con archivos adjuntos también muestran Adjuntos, donde puedes guardar un archivo o elegir Guardar todo… en una carpeta.',
            bookmarksDrag:
                'Arrastra el control de seis puntos para reordenar o anidar marcadores. En el navegador, activa primero Editar marcadores.',
            li5: 'Barra de estado inferior: ruta del archivo, tamaño, zoom, estado de guardado y «Mostrar en la carpeta».',
        },
        unsigned: {
            heading: 'Instalar builds de escritorio',
            intro: 'Descarga la versión para tu ordenador desde la web de EVB Viewer o desde la página oficial de versiones en GitHub.',
            li1: 'Instala siempre archivos publicados en las versiones de {repo}.',
            li2: 'Windows SmartScreen puede mostrar una advertencia con el instalador EXE independiente; sigue los pasos para Windows abajo si aparece.',
            macosHeading: 'macOS (DMG):',
            macosLi1: 'Abre el DMG y arrastra EVB Viewer a Aplicaciones.',
            macosLi2:
                'Las compilaciones de macOS están firmadas con Developer ID y notarizadas por Apple. Inicia EVB Viewer desde Aplicaciones. Si no puedes actualizar esa copia, pide ayuda a un administrador o instala una copia en la carpeta Aplicaciones de tu carpeta de usuario.',
            windowsHeading: 'Windows (EXE):',
            windowsLi1: 'Ejecuta el instalador EXE desde Descargas.',
            windowsLi2: 'Si aparece SmartScreen, haz clic en {moreInfo} y luego en {runAnyway}.',
            windowsLi3:
                'Completa la instalación y abre EVB Viewer desde el menú Inicio o el acceso directo del escritorio. Las futuras actualizaciones se instalan en la aplicación.',
            androidHeading: 'Instalación en Android',
            androidSource:
                'Descarga el APK firmado desde la página de descargas de EVB Viewer. La aplicación no se distribuye a través de Google Play.',
            androidVerify:
                'Usa AppVerifier o ejecuta {command} y compara la huella SHA-256 del certificado de firma con la de la página de descargas.',
            androidInstall:
                'Permite que el navegador instale aplicaciones desconocidas, abre el APK y pulsa Instalar. Después puedes revocar el permiso.',
            androidUpdates: 'Recibirás las próximas actualizaciones en la aplicación.',
            androidOcr: 'Los modelos de OCR se descargan la primera vez que usas cada idioma.',
            linuxHeading: 'Linux (DEB):',
            linuxLi1:
                'Guarda tu trabajo y cierra EVB Viewer y cualquier asistente que lo use antes de instalar. Instala el DEB con tu gestor de paquetes o haciendo doble clic en el centro de software.',
            linuxLi2: 'En la carpeta de descargas, ejecuta {command} con el nombre del archivo .deb descargado.',
            linuxLi3:
                'Después de instalar, abre EVB Viewer desde el lanzador de aplicaciones de tu escritorio. Las instalaciones DEB compatibles con polkit y systemd reciben actualizaciones dentro de la aplicación; en caso contrario ofrece una descarga manual.',
        },
        commands: {
            openFile: 'Archivo → Abrir archivo...',
            openRecent: 'Abrir reciente',
            convertToPdf: 'Convertir a PDF...',
            exportDocx: 'Exportar documento de Word…',
            exportImages: 'Exportar imágenes',
            exportMultiPageTiff: 'Exportar TIFF multipágina',
            captureRegion: 'Capturar región',
        },
        openCombine: {
            heading: 'Abrir y combinar archivos',
            intro: 'Usa {menuPath} para abrir archivos compatibles. Los flujos del navegador cubren PDF, archivos DjVu e imágenes comunes; escritorio es mejor para limpieza de escaneos y trabajos de combinación más grandes.',
            li1: 'Los tipos de archivo compatibles incluyen PDF, DjVu, PNG, JPG/JPEG, TIFF, BMP, WEBP y GIF.',
            li2: 'Puedes seleccionar varios PDF, archivos DjVu o imágenes a la vez. La combinación en navegador está limitada por memoria; usa escritorio para lotes mayores.',
            li3: 'En escritorio, un solo archivo conserva su nombre con .pdf y un PDF combinado se abre sin guardar; Guardar como propone un nombre como {example} junto al primer archivo seleccionado.',
            li4: 'En escritorio, la lista de Combinar muestra cuántas páginas tiene cada archivo, conserva tu lista cuando miras otra página y sigue ejecutándose mientras lees. El resultado combinado se abre en una pestaña nueva para mantener intacto el trabajo actual.',
            li5: '{openRecent} mantiene el historial e incluye un comando para borrar archivos recientes. En escritorio, los libros se vuelven a abrir donde los dejaste; desactiva «Reabrir los documentos donde los dejé» en Ajustes si prefieres empezar por la primera página.',
            convertIntro: 'Abre un archivo DjVu. Haz clic en {menuPath} encima de la primera página y elige las opciones de conversión.',
        },
        tabsSplits: {
            heading: 'Pestañas y editor dividido',
            intro: 'Las pestañas permiten reordenar con arrastrar, cerrar con clic medio, indicadores de cambios sin guardar y acciones contextuales.',
            li1: 'Haz clic derecho en la pestaña del PDF → Dividir a la derecha. Ambos paneles muestran el mismo archivo.',
            li2: 'Desplázate por el panel derecho. El panel izquierdo no se mueve.',
            li3: 'Los paneles divididos incluyen un divisor arrastrable para reequilibrar el espacio del diseño.',
            li4: 'Cierra la pestaña derecha con ×. La pestaña original sigue abierta.',
        },
        pagesPanel: {
            heading: 'Panel de páginas y ordenación',
            li1: 'Haz clic en una miniatura para saltar a una página.',
            li2: 'Usa {shift} + clic para selección de rango y {cmdCtrl} + clic para alternar selección múltiple.',
            li3: 'La barra de herramientas de selección permite rotar, extraer a un PDF nuevo, exportar páginas, eliminar y deseleccionar rápido.',
            li4: 'Haz clic derecho en miniaturas seleccionadas para acciones contextuales de página: insertar antes/después, seleccionar todo, invertir selección.',
            li5: 'Arrastra miniaturas para reordenar páginas.',
            li6: 'Suelta archivos externos entre miniaturas para insertar páginas directamente en el documento.',
            li7: 'En escritorio, Páginas → Dividir páginas en dos divide páginas dobles escaneadas en dos páginas dentro del PDF abierto, y Páginas → Combinar dos páginas en una coloca pares de páginas lado a lado en un PDF nuevo.',
        },
        annotations: {
            heading: 'Anotaciones y notas',
            intro: 'El panel de anotaciones ofrece herramientas de creación, controles de estilo y gestión de notas.',
            li1: 'Las herramientas incluyen texto libre, dibujo a mano alzada, nota adhesiva, resaltado, subrayado, línea ondulada, tachado, rectángulo, círculo, línea y flecha. El modo tableta digitalizadora mantiene activas las herramientas con grosor fijo (sin sensibilidad a la presión del lápiz).',
            li2: 'El editor de estilo controla color de herramienta, trazo/relleno, grosor y tamaño de texto cuando corresponde.',
            li3: 'Las notas adhesivas pueden crearse desde texto seleccionado o colocarse en cualquier posición de una página.',
            li4: 'La lista de notas permite filtrar, enfocar rápido, copiar texto y eliminar.',
            li5: 'En escritorio, una nota abierta se sitúa junto a la página, crece al escribir y se desplaza con su página; Eliminar nota está en el menú de la nota y se puede deshacer. En el navegador, al hacer doble clic se abre una ventana emergente.',
        },
        ocrExport: {
            heading: 'OCR y exportaciones',
            intro: 'Limpia primero las páginas escaneadas y después reconoce el texto. Puedes hacerlo en el navegador, en la extensión de Chrome o en la aplicación de escritorio.',
            li1: 'La ventana de OCR admite modos de todas las páginas, página actual o rango personalizado.',
            li2: 'Busca idiomas por nombre o código; el selector los agrupa en Seleccionados, Instalados y Disponibles para descargar.',
            li3: 'Puedes detener el OCR en curso y seguir el progreso página por página. En escritorio, detener el reconocimiento de texto conserva las páginas ya terminadas.',
            li4: 'Cuando el OCR termina, el documento queda buscable y listo para exportar texto.',
            li5: '{command} está disponible desde el menú Archivo, Más herramientas, Revisar texto y el diálogo de OCR cuando termina el reconocimiento.',
            li6: '{exportImages} y {exportTiff} ofrecen selección de alcance de páginas (todas/actual/rango/seleccionadas).',
            li7: '{captureRegion} copia una región seleccionada al portapapeles; pulsa {esc} para cancelar el modo de captura.',
        },
        menusShortcuts: {
            heading: 'Menús y atajos',
            menuCol: 'Menú',
            menuActionsCol: 'Qué controla',
            actionCol: 'Acción',
            shortcutCol: 'Atajo',
            menuFile: 'Archivo',
            menuFileActions:
                'Abrir archivo, Abrir reciente, Combinar archivos a PDF, Guardar, Guardar como, Imprimir, Exportar PDF… (escritorio), Exportar documento de Word/Imágenes/TIFF, mantenimiento de PDF, Nueva pestaña, Volver a abrir pestaña cerrada, Cerrar pestaña',
            menuActions: 'Editar',
            menuActionsActions:
                'Deshacer, Rehacer, Cortar, Copiar, Copiar como párrafos, Pegar, Seleccionar todo, Buscar / Buscar siguiente / Buscar anterior',
            menuPages: 'Páginas',
            menuPagesActions:
                'Eliminar, extraer, girar, insertar, Insertar página en blanco, Dividir páginas en dos y Combinar dos páginas en una (escritorio), recortar, igualar tamaños de página y numerar páginas',
            menuView: 'Ver',
            menuViewActions:
                'Zoom, disposición de páginas, Ocultar los márgenes (escritorio), Páginas de derecha a izquierda (escritorio), girar vista, navegación de páginas, Mano/Selección de texto, Capturar región, Barra lateral, Pantalla completa, dividir y maximizar paneles, Modo tableta digitalizadora, Nueva pizarra',
            menuAnnotate: 'Anotar',
            menuAnnotateActions:
                'Panel Anotaciones (resaltar, subrayar, tachar, línea ondulada, texto, dibujar, formas), Añadir nota, Insertar imagen desde archivo, Pegar imagen desde el portapapeles',
            menuScanOcr: 'Escaneo y OCR',
            menuScanOcrActions: 'Limpiar escaneo, Reconocer texto (OCR), Revisar texto',
            menuWindow: 'Ventana',
            menuWindowActions: 'Mover una pestaña a una ventana nueva o existente, o combinar ventanas',
            menuHelp: 'Ayuda',
            menuHelpActions:
                'Guía de usuario, Atajos de teclado, Informar de un problema, Solución de problemas (Administrador de tareas y registros), Agradecimientos y Buscar actualizaciones / Acerca de EVB Viewer (Windows/Linux)',
            shortcutOpenFile: 'Abrir archivo',
            shortcutSave: 'Guardar',
            shortcutSaveAs: 'Guardar como',
            shortcutExportDocx: 'Exportar documento de Word',
            shortcutNewTab: 'Nueva pestaña',
            shortcutCloseTab: 'Cerrar pestaña',
            shortcutUndo: 'Deshacer',
            shortcutRedo: 'Rehacer',
            shortcutZoomIn: 'Acercar',
            shortcutZoomOut: 'Alejar',
            shortcutActualSize: 'Tamaño real',
            shortcutFitWidth: 'Ajustar al ancho',
            shortcutFitHeight: 'Ajustar a la altura',
            shortcutSplitEditor: 'Nuevo panel a la derecha',
            shortcutFind: 'Buscar en el documento',
            shortcutCycleTabs: 'Cambiar entre pestañas',
            contextMenuNote:
                'La mayoría de los controles de edición y diseño están disponibles tanto desde menús como desde los menús contextuales de pestaña/página. En escritorio, Esc hace una sola cosa por pulsación: cierra un menú, un diálogo o una nota abierta, cancela una herramienta o selección, o sale de pantalla completa.',
            repoNote: 'Para errores y solicitudes de funciones, consulta el repositorio del proyecto.',
        },
        accessibility: {
            heading: 'Lectores de pantalla y acceso por teclado',
            intro: 'La aplicación de escritorio expone sus menús, barra de herramientas, barra lateral, Configuración, diálogos y páginas PDF visibles a los lectores de pantalla del sistema (VoiceOver en macOS, Narrador y NVDA en Windows, Orca en Linux).',
            li1: 'Los PDF etiquetados exponen encabezados, enlaces, figuras con texto alternativo y bloques de texto; los PDF sin etiquetar exponen el texto en orden de lectura, y las anotaciones de la página se exponen después del texto de la página además de en el panel Anotaciones.',
            li2: 'Puedes seleccionar texto disponible mediante un lector de pantalla. Los escaneos que solo contienen imágenes necesitan OCR primero. En Limpieza de escaneos, enfoca un control y usa las flechas. Mantén pulsada Mayús para moverlo más.',
            li3: 'Las comprobaciones automáticas del árbol de accesibilidad pasan; las pruebas de lectura en vivo con VoiceOver, Narrador, NVDA y Orca siguen en curso.',
        },
        license: {
            heading: 'Licencia',
            text: 'MIT. Copyright © 2026 Eugene Barsky.',
        },
    },
} as const;
