export default {
    app: {
        title: 'EVB Viewer',
        description:
            'Herramientas sin conexión para limpiar escaneos sin procesar y archivos DjVu, hacer OCR, añadir anotaciones y exportar PDF en macOS, Windows y Linux. Gratis y con licencia MIT.',
        seo: { titleTemplate: '{title} · EVB Viewer' },
    },
    header: {
        nav: {
            home: 'Inicio',
            features: 'Funciones',
            docs: 'Documentación',
        },
        github: 'GitHub',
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
        title: 'Tutoriales',
        overview: 'Vídeos breves e instrucciones paso a paso para EVB Viewer.',
        copy: 'Copiar enlace',
        copied: 'Enlace copiado',
        manualCopy: 'Copia este enlace manualmente:',
        extractPages: {
            title: 'Seleccionar y extraer páginas de un PDF',
            description: 'Guarda solo las páginas que necesitas en otro PDF. En el vídeo elegimos las páginas 2, 3 y 5.',
            open: 'Abre la pestaña Páginas',
            openText: 'Abre el PDF y elige Páginas en el panel lateral. En el móvil, pulsa el botón del panel lateral junto al menú.',
            select: 'Marca las páginas',
            selectText:
                'Pasa el cursor sobre la miniatura y marca la casilla de la esquina superior izquierda. En el móvil ya está visible. Pulsar la miniatura solo lleva a esa página.',
            extract: 'Extraer a nuevo PDF',
            extractText:
                'Elige el icono de la hoja con la flecha hacia abajo al pie del panel. Guarda el archivo con otro nombre si se te solicita o búscalo en Descargas.',
        },
    },
    home: {
        seo: {
            title: 'Aplicación web de EVB Viewer y descargas de escritorio',
            androidDescription:
                'Usa EVB Viewer en la web o descárgalo para Android, macOS, Windows o Linux. Abre documentos escaneados, aplica OCR y guarda PDF con texto buscable.',
            ogTitle: 'EVB Viewer para trabajo documental en web y escritorio',
            ogDescription:
                'Convierte escaneos sin procesar y archivos DjVu en PDF buscables y anotables con limpieza, OCR, anotación y exportación sin conexión en macOS, Windows y Linux. Gratis y con licencia MIT.',
        },
        hero: {
            lede: 'EVB Viewer limpia escaneos sin procesar y archivos DjVu, reconoce su texto y guarda PDF con búsqueda y anotaciones. Funciona sin conexión en macOS, Windows y Linux, y es gratuito con licencia MIT.',
            title: 'Convierte escaneos sin procesar en PDF buscables',
            iosWebApp: 'En iPhone o iPad, usa la aplicación web.',
            downloadFor: 'Descargar para {platform}',
            downloadForArch: 'Descargar para {platform} ({arch})',
            downloadInstaller: 'Descargar {installerLabel}',
            browseInstallers: 'Ver todos los instaladores',
            chromeExtension: 'Extensión de Chrome',
            openInBrowser: 'Usar en el navegador',
            detectionUnavailable:
                'La detección automática del instalador no está disponible. Aun así puedes abrir la app web o elegir un build de escritorio abajo.',
            suggestedDevice: 'Build de escritorio sugerido: {installerLabel}',
            published: 'Publicado el {date}',
        },
        film: {
            ariaLabel: 'Grabación de EVB Viewer: un escaneo sin procesar de 1880 se limpia, se reconoce en alemán y se busca «Edessa».',
            play: 'Reproducir la grabación',
            pause: 'Pausar la grabación',
            position: 'Posición de la grabación',
            caption: 'Un escaneo de una obra de dominio público de 1880, primero en 3D y luego en EVB Viewer.',
        },
        installers: {
            heading: 'Descargas de escritorio',
            description:
                'Los builds de escritorio añaden limpieza de escaneos, integración nativa con el sistema operativo y flujos más pesados, como combinaciones grandes. El instalador recomendado se basa en tu dispositivo actual, pero todos los builds siguen disponibles.',
            loading: 'Cargando enlaces de la versión más reciente...',
            error: 'No se pudieron cargar los artefactos de la versión en este momento.',
            retry: 'Reintentar',
            selectLabel: 'Seleccionar instalador',
            details: '{name} · {size}',
            downloadSelected: 'Descargar instalador seleccionado',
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
                macos: 'Para Macs con Apple Silicon (chips de la serie M).',
                windows: 'La mayoría de los PC Windows usan Intel/AMD 64-bit; elige ARM64 para dispositivos Snapdragon o ARM.',
                linux: 'Paquetes DEB para Ubuntu, Debian y sus derivadas.',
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
                    title: 'OCR en 30 idiomas',
                    text: 'Tesseract con los modelos tessdata_best añade una capa de texto con búsqueda. El inglés y el ruso vienen incluidos; los demás idiomas se descargan una vez, cuando los eliges.',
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
                    text: 'Guarda el resultado como PDF o exporta páginas a PNG, JPG, TIFF o DOCX.',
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
                    answer: 'No. La aplicación de escritorio limpia, reconoce, anota y exporta los documentos en tu ordenador y funciona sin conexión. La aplicación web y la extensión de Chrome procesan localmente en tu navegador los archivos que abres.',
                },
                languages: {
                    question: '¿Qué idiomas reconoce el OCR?',
                    answer: 'Unos 30, entre ellos inglés, alemán, francés, ruso, griego, hebreo, árabe y siríaco. El inglés y el ruso vienen con la aplicación; los demás modelos se descargan una vez, la primera vez que los eliges. La aplicación web lee los mismos idiomas.',
                },
                formats: {
                    question: '¿Qué archivos abre?',
                    answer: 'PDF, DjVu, PNG, JPEG, TIFF, BMP, WebP y GIF. Puedes combinar varios en un solo PDF.',
                },
                browser: {
                    question: '¿Puedo usarlo sin instalar nada?',
                    answer: 'Sí, en {webAppUrl}. La aplicación web abre PDF, archivos DjVu e imágenes locales, hace OCR en los mismos idiomas que la aplicación de escritorio y edita, guarda, combina y optimiza documentos grandes; para producir un escaneo limpio todavía se necesita la aplicación de escritorio.',
                },
                chromeExtension: {
                    question: '¿Hay una extensión para Chrome?',
                    answer: 'Sí, en Chrome Web Store. Sustituye el visor de PDF integrado de Chrome y abre enlaces PDF y DjVu directamente en EVB Viewer con búsqueda, anotaciones, edición de páginas, OCR y limpieza de escaneos, manteniéndolo todo localmente en tu navegador. Activa «Permitir acceso a URL de archivo» en los ajustes de la extensión de Chrome para abrir también archivos locales.',
                },
                assistant: {
                    question: '¿Usa IA?',
                    answer: 'EVB Assistant es opcional y está desactivado por defecto. Si lo activas, usa tu propia cuenta de Codex o Claude y puede exponer un servidor MCP local; la limpieza de escaneos, el OCR, la búsqueda y la exportación nunca lo usan.',
                },
            },
        },
        entryPoints: {
            heading: 'Elige el punto de entrada correcto',
            description:
                'Empieza en la app web para archivos locales rápidos, añade la extensión de Chrome para abrir enlaces PDF y DjVu directamente en Chrome, o instala la app de escritorio para integración nativa con el sistema y flujos más pesados.',
            web: {
                title: 'App web',
                description:
                    'Ideal para abrir PDF locales, archivos DjVu e imágenes comunes de inmediato y luego revisar, marcar y exportar sin instalar nada.',
                point1: 'Flujos de trabajo de PDF, DjVu e imágenes',
                point2: 'Sin fricción de instalación ni actualizaciones',
                point3: 'Genial para revisión rápida, marcado, edición de páginas, OCR y exportación',
                action: 'Abrir app web',
            },
            chromeExtension: {
                title: 'Extensión de Chrome',
                description: 'Ideal cuando abres enlaces PDF y DjVu en Chrome y quieres que EVB Viewer sustituya al visor integrado.',
                point1: 'Sustituye el visor de PDF de Chrome y abre enlaces DjVu',
                point2: 'Ejecuta búsqueda, anotaciones, edición de páginas, OCR y limpieza de escaneos localmente',
                point3: 'Acceso opcional a archivos locales y modo incógnito en los ajustes de Chrome',
                action: 'Instalar desde Chrome Web Store',
            },
            desktop: {
                title: 'App de escritorio',
                description:
                    'Ideal para limpieza de escaneos, integración nativa con el sistema, trabajos de combinación más grandes y flujos que necesitan más que los límites de memoria del navegador.',
                point1: 'Limpieza de escaneos antes del OCR',
                point2: 'Trabajos mayores de combinación y exportación',
                point3: 'Diálogos nativos de escritorio e integración con el sistema',
                action: 'Ver builds de escritorio',
            },
        },
        explore: {
            heading: 'Explora el producto en contexto',
            description:
                'Usa las páginas detalladas para orientarte sobre funciones de navegador frente a escritorio y consultar una guía práctica de usuario.',
            featuresPage: 'Abrir página completa de funciones',
            docsPage: 'Abrir documentación completa',
        },
    },
    features: {
        seo: {
            title: 'Funciones de EVB Viewer para navegador y escritorio',
            ogTitle: 'Vista general de funciones de EVB Viewer',
            ogDescription:
                'Mira qué cubre EVB Viewer en el navegador hoy y qué añade la app de escritorio para limpieza de escaneos, integración nativa con el sistema y trabajos más grandes.',
        },
        hero: {
            badge: 'Limpieza nativa de escaneos y OCR',
            title: 'Limpia escaneos sin procesar, luego busca y anota el PDF',
            subtitle:
                'EVB Viewer funciona sin conexión en macOS, Windows y Linux. Su motor nativo en Rust endereza, elimina motas, binariza, recorta y divide páginas dobles. El OCR de Tesseract con modelos tessdata-best admite 30 idiomas. Está pensado para archivistas, bibliotecarios, historiadores, filólogos y personas que mantienen bibliotecas personales de escaneos.',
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
                    'Los flujos del navegador abren PDF locales, archivos DjVu e imágenes comunes. La app de escritorio añade limpieza de escaneos y evita los límites de memoria del navegador en trabajos más pesados.',
            },
            ocr: {
                title: 'OCR con salida buscable',
                description:
                    'El OCR se ejecuta localmente en el navegador y en los builds de escritorio y conserva el resultado buscable dentro del documento editado. Ambos leen los mismos idiomas, unos 30.',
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
                'Una sesión típica de EVB Viewer empieza con trabajo rápido en el navegador y pasa al escritorio cuando la limpieza de escaneos o la escala lo requieren.',
            load: {
                title: 'Empieza en el navegador',
                body: 'Abre un PDF local, un archivo DjVu o una imagen de inmediato cuando una instalación retrasaría la tarea.',
            },
            review: {
                title: 'Revisa y anota',
                body: 'Busca, comenta, resalta, compara y reorganiza páginas sin salir del espacio de trabajo.',
            },
            edit: {
                title: 'Pasa al escritorio para limpieza o escala',
                body: 'Instala la app de escritorio para limpieza de escaneos, integración nativa con el sistema y trabajos mayores de combinación/exportación.',
            },
            export: {
                title: 'Exporta el resultado',
                body: 'Guarda el resultado en el formato que necesita el flujo de trabajo en lugar de reconstruir el documento en otro sitio.',
            },
        },
        platforms: {
            heading: 'Matriz de disponibilidad',
            description: 'EVB Viewer abarca la app web, una extensión para Chrome y tres sistemas operativos de escritorio.',
            colOs: 'Superficie',
            colArch: 'Disponibilidad',
            colInstallers: 'Cómo se entrega',
            web: 'App web',
            webArch: 'Navegador de escritorio moderno',
            webInstallers: 'Sin instalación',
            chrome: 'Chrome',
            chromeExtension: 'Extensión de Chrome',
            chromeArch: 'Chrome 128+ y navegadores Chromium',
            chromeInstallers: 'Chrome Web Store',
            macOs: 'macOS',
            macArch: 'arm64',
            macInstallers: 'DMG',
            windows: 'Windows',
            winArch: 'x64, arm64',
            winInstallers: 'Instalador NSIS EXE',
            linux: 'Linux',
            linuxArch: 'x64, arm64',
            android: 'Android',
            androidArch: 'arm64, Android 10+',
            androidInstallers: 'APK firmado, actualizaciones en la aplicación',
            linuxInstallers: 'DEB',
        },
    },
    docs: {
        seo: {
            title: 'Documentación de EVB Viewer para flujos en navegador y escritorio',
            ogTitle: 'Guía de usuario de EVB Viewer',
            ogDescription:
                'Empieza con la app del navegador para archivos locales y OCR, y luego instala la app de escritorio cuando necesites limpieza de escaneos, integración nativa con el sistema o trabajos mayores de combinación/exportación.',
        },
        hero: {
            title: 'Guías para la app del navegador y la de escritorio',
            subtitle:
                'Empieza con la app web para trabajo rápido con PDF, DjVu e imágenes locales, OCR incluido, y luego pasa a la app de escritorio para limpieza de escaneos, integración nativa con el sistema o trabajos mayores de combinación/exportación.',
        },
        guideCardAction: 'Ir a la sección',
        browserQuickstart: {
            heading: 'Inicio rápido en navegador',
            intro: 'Usa la app web cuando el trabajo comienza con un PDF local, un archivo DjVu o una imagen común y quieres avanzar de inmediato.',
            li1: 'Abre un PDF, archivo DjVu o imagen compatible directamente en el espacio de trabajo del navegador.',
            li2: 'Usa búsqueda, notas, resaltados, reordenación de páginas, recorte, OCR y exportación sin instalar la app de escritorio. Reserva los lotes de combinación muy grandes para escritorio.',
            li3: 'Los flujos del navegador son mejores para archivos ligeros, ciclos rápidos de revisión y lotes de combinación limitados.',
            li4: 'El OCR en el navegador lee los mismos idiomas que la app de escritorio; pasa a la app de escritorio para limpieza de escaneos.',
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
            repository: 'Repositorio',
            workspaceOverview: 'Vista general del espacio de trabajo',
            unsignedInstallation: 'Instalar builds sin firmar',
            openAndCombine: 'Abrir y combinar archivos',
            tabsAndSplits: 'Pestañas y editor dividido',
            windowManagement: 'Gestión de ventanas',
            pagesPanel: 'Panel de páginas y ordenación',
            annotationsNotes: 'Anotaciones y notas',
            bookmarksPanel: 'Panel de marcadores',
            searchNavigation: 'Búsqueda y navegación',
            ocrExport: 'OCR y exportaciones',
            menusShortcuts: 'Menús y atajos',
            license: 'Licencia',
        },
        workspace: {
            heading: 'Vista general del espacio de trabajo',
            intro: 'EVB Viewer es un espacio de trabajo documental que abarca navegador y escritorio. El navegador abre PDF locales, archivos DjVu e imágenes y hace OCR; el escritorio añade limpieza de escaneos, integración nativa con el sistema y más margen para trabajos grandes.',
            li1: 'Arriba: barra de pestañas para abrir, reordenar, dividir y mover pestañas.',
            li2: 'Debajo de las pestañas: barra de herramientas para guardar, exportar, OCR, zoom, modo selección/mano y configuración.',
            li3: 'Centro: visor de documentos con diseños de página única o enfrentadas.',
            li4: 'Barra lateral izquierda: paneles de anotaciones, páginas, marcadores y búsqueda.',
            li5: 'Barra de estado inferior: ruta del archivo, tamaño, zoom, estado de guardado y "mostrar en carpeta".',
        },
        unsigned: {
            heading: 'Instalar builds de escritorio',
            intro: 'Usa builds de escritorio para limpieza de escaneos, integración nativa con el sistema y flujos más pesados como combinaciones grandes. Descarga instaladores desde la sección de descargas de EVB Viewer o desde las versiones oficiales.',
            li1: 'Instala siempre archivos publicados en las versiones de {repo}.',
            li2: 'Si tu sistema operativo muestra una advertencia, usa los pasos de anulación por plataforma a continuación.',
            macosHeading: 'macOS (DMG):',
            macosLi1: 'Abre el DMG y arrastra EVB Viewer a Aplicaciones.',
            macosLi2: 'En el primer inicio, si macOS bloquea la app, haz clic derecho en la app y elige {open}.',
            macosLi3: 'Si hace falta: Ajustes del Sistema > Privacidad y seguridad, luego haz clic en {openAnyway}.',
            windowsHeading: 'Windows (EXE):',
            windowsLi1: 'Ejecuta el instalador EXE desde Descargas.',
            windowsLi2: 'Si aparece SmartScreen, haz clic en {moreInfo} y luego en {runAnyway}.',
            windowsLi3: 'Completa la instalación y abre EVB Viewer desde el menú Inicio o el acceso directo del escritorio.',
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
            linuxLi1: 'Instala con tu gestor de paquetes o haz doble clic en el DEB en tu centro de software.',
            linuxLi2: 'Opción de CLI: {command}.',
            linuxLi3: 'Después de instalar, abre EVB Viewer desde el lanzador de aplicaciones de tu escritorio.',
        },
        openCombine: {
            heading: 'Abrir y combinar archivos',
            intro: 'Usa {menuPath} para abrir archivos compatibles. Los flujos del navegador cubren PDF, archivos DjVu e imágenes comunes; escritorio es mejor para limpieza de escaneos y trabajos de combinación más grandes.',
            li1: 'Los tipos de archivo compatibles incluyen PDF, DjVu, PNG, JPG/JPEG, TIFF, BMP, WEBP y GIF.',
            li2: 'Puedes seleccionar varios PDF, archivos DjVu o imágenes a la vez. La combinación en navegador está limitada por memoria; usa escritorio para lotes mayores.',
            li3: 'El nombre del archivo generado sigue el primer archivo seleccionado, por ejemplo {example}.',
            li4: 'Si ya hay un documento abierto, la salida combinada se abre en una pestaña nueva para mantener intacto el trabajo actual.',
            li5: '{openRecent} mantiene el historial e incluye un comando para borrar archivos recientes.',
            convertIntro:
                '{menuPath} tiene dos comportamientos: en modo DjVu abre opciones de conversión DjVu; de lo contrario abre la selección de archivos y crea un PDF desde las fuentes seleccionadas.',
        },
        tabsSplits: {
            heading: 'Pestañas y editor dividido',
            intro: 'Las pestañas permiten reordenar con arrastrar, cerrar con clic medio, indicadores de cambios sin guardar y acciones contextuales.',
            li1: 'Haz clic derecho en una pestaña para abrir comandos de contexto para dividir, enfocar, mover/copiar pestaña y transferir ventana.',
            li2: '{menuPath} divide hacia la derecha, izquierda, arriba o abajo.',
            li3: 'Los paneles divididos incluyen un divisor arrastrable para reequilibrar el espacio del diseño.',
            li4: '{command} cambia el panel activo sin mover archivos.',
            li5: '{moveTab} mueve la pestaña; {copyTab} duplica el estado de la vista.',
        },
        windowMgmt: {
            heading: 'Gestión de ventanas',
            intro: 'EVB Viewer puede mover pestañas entre ventanas nativas y fusionar espacios de trabajo completos.',
            li1: '{menuPath} separa la pestaña actual.',
            li2: '{menuPath} transfiere la pestaña a otra ventana abierta de EVB Viewer.',
            li3: '{menuPath} mueve todas las pestañas a una ventana de destino seleccionada.',
            li4: 'Cuando una transferencia vacía una ventana de origen, esa ventana se cierra automáticamente.',
            li5: 'El menú contextual de pestaña incluye comandos por pestaña para moverla a otra ventana.',
        },
        pagesPanel: {
            heading: 'Panel de páginas y ordenación',
            li1: 'Haz clic en una miniatura para saltar a una página.',
            li2: 'Usa {shift} + clic para selección de rango y {cmdCtrl} + clic para alternar selección múltiple.',
            li3: 'La barra de herramientas de selección permite rotar, extraer a un PDF nuevo, exportar páginas, eliminar y deseleccionar rápido.',
            li4: 'Haz clic derecho en miniaturas seleccionadas para acciones contextuales de página: insertar antes/después, seleccionar todo, invertir selección.',
            li5: 'Arrastra miniaturas para reordenar páginas.',
            li6: 'Suelta archivos externos entre miniaturas para insertar páginas directamente en el documento.',
        },
        annotations: {
            heading: 'Anotaciones y notas',
            intro: 'El panel de anotaciones ofrece herramientas de creación, controles de estilo y gestión de notas.',
            li1: 'Las herramientas incluyen texto libre, resaltado, subrayado, tachado, rectángulo, círculo, línea y flecha.',
            li2: 'El editor de estilo controla color de herramienta, trazo/relleno, grosor y tamaño de texto cuando corresponde.',
            li3: 'Las notas adhesivas pueden crearse desde texto seleccionado o colocarse en cualquier posición de una página.',
            li4: 'La lista de notas permite filtrar, enfocar rápido, copiar texto y eliminar.',
            li5: 'Al hacer doble clic en una nota se abre su ventana emergente para edición enfocada.',
        },
        bookmarksPanelSection: {
            heading: 'Panel de marcadores',
            li1: 'Modos de visualización: solo nivel superior, totalmente expandido o ruta actual expandida.',
            li2: 'El modo de edición permite crear marcadores, renombrar, insertar hermanos/hijos y eliminar.',
            li3: 'Las acciones contextuales de marcadores incluyen negrita, cursiva y color de texto personalizado.',
            li4: 'El rango de estilo permite definir un estilo en un marcador inicial y aplicarlo a un rango contiguo.',
            li5: 'Arrastrar y soltar permite reordenar el árbol de marcadores.',
        },
        search: {
            heading: 'Búsqueda y navegación',
            li1: 'Pulsa {shortcut} para saltar a la pestaña de búsqueda de la barra lateral.',
            li2: 'La búsqueda recorre las páginas y muestra progreso mientras indexa documentos grandes.',
            li3: 'Usa {enter} para la siguiente coincidencia y {shiftEnter} para la anterior.',
            li4: 'Haz clic en cualquier resultado para ir directamente a esa coincidencia en el documento.',
            li5: 'El desplegable de página controla saltos rápidos y funciona con etiquetas de página personalizadas.',
        },
        ocrExport: {
            heading: 'OCR y exportaciones',
            intro: 'Las exportaciones están disponibles en todo el producto. El OCR se ejecuta localmente en el navegador y en los builds de escritorio en los mismos idiomas; la limpieza de escaneos está disponible en la extensión de Chrome y en los builds de escritorio.',
            li1: 'La ventana de OCR admite modos de todas las páginas, página actual o rango personalizado.',
            li2: 'La selección de idioma se agrupa por familias de escritura para configurar más rápido.',
            li3: 'Puedes cancelar un OCR en curso y supervisar el progreso página por página.',
            li4: 'Cuando el OCR termina, el documento queda buscable y listo para exportar texto.',
            li5: '{command} está disponible desde la barra de herramientas y la ventana de OCR.',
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
                'Abrir archivo, Abrir reciente, Guardar, Guardar como, Exportar DOCX/Imágenes/TIFF, Convertir a PDF, Nueva pestaña, Cerrar pestaña',
            menuActions: 'Acciones',
            menuActionsActions: 'Deshacer, Rehacer, Copiar',
            menuPages: 'Páginas',
            menuPagesActions: 'Eliminar páginas seleccionadas, extraer páginas seleccionadas, rotar, insertar páginas',
            menuView: 'Ver',
            menuViewActions:
                'Controles de zoom, modos de ajuste, modos de diseño de página, dividir/enfocar/mover/copiar paneles del editor',
            menuWindow: 'Ventana',
            menuWindowActions: 'Mover pestaña activa a nueva ventana, mover pestaña activa a otra ventana, fusionar esta ventana en',
            menuHelp: 'Ayuda',
            menuHelpActions: 'Acerca de EVB Viewer',
            shortcutOpenFile: 'Abrir archivo',
            shortcutSave: 'Guardar',
            shortcutSaveAs: 'Guardar como',
            shortcutExportDocx: 'Exportar DOCX',
            shortcutNewTab: 'Nueva pestaña',
            shortcutCloseTab: 'Cerrar pestaña',
            shortcutUndo: 'Deshacer',
            shortcutRedo: 'Rehacer',
            shortcutZoomIn: 'Acercar',
            shortcutZoomOut: 'Alejar',
            shortcutActualSize: 'Tamaño real',
            shortcutFitWidth: 'Ajustar al ancho',
            shortcutFitHeight: 'Ajustar a la altura',
            shortcutSplitEditor: 'Dividir editor a la derecha',
            shortcutFind: 'Buscar en el documento',
            shortcutCycleTabs: 'Cambiar entre pestañas',
            contextMenuNote:
                'La mayoría de los controles de edición y diseño están disponibles tanto desde menús como desde los menús contextuales de pestaña/página.',
            repoNote: 'Para errores y solicitudes de funciones, consulta el repositorio del proyecto.',
        },
        license: {
            heading: 'Licencia',
            text: 'MIT. Copyright © 2026 Eugene Barsky.',
        },
    },
    languages: {
        en: 'English',
        ru: 'Русский',
        fr: 'Français',
        de: 'Deutsch',
        es: 'Español',
        it: 'Italiano',
        pt: 'Português',
        nl: 'Nederlands',
    },
} as const;
