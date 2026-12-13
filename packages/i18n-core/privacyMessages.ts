import type { TLocale } from '@i18n-core/localeCodes';

export interface IPrivacySectionMessages {
    heading: string;
    body: string;
}

export interface IPrivacyMessages {
    seo: {
        title: string;
        description: string;
    };
    hero: {
        title: string;
        subtitle: string;
        effectiveDate: string;
    };
    documents: IPrivacySectionMessages;
    assistant: IPrivacySectionMessages;
    diagnostics: IPrivacySectionMessages;
    analytics: IPrivacySectionMessages;
    extension: IPrivacySectionMessages;
    settings: IPrivacySectionMessages;
    storage: IPrivacySectionMessages;
    retention: IPrivacySectionMessages;
    contact: {
        heading: string;
        body: string;
    };
}

export const PRIVACY_MESSAGES = {
    en: {
        seo: {
            title: 'Privacy Policy',
            description: 'Privacy policy for EVB Viewer desktop, browser, website, and optional assistant features.',
        },
        hero: {
            title: 'Privacy Policy',
            subtitle: 'How EVB Viewer handles documents, settings, analytics, and optional assistant features.',
            effectiveDate: 'Effective December 13, 2026',
        },
        documents: {
            heading: 'Documents and local processing',
            body: 'EVB Viewer opens documents selected by you. Desktop document viewing, OCR, annotation, page operations, and export are performed on your device. The browser app processes selected documents in your browser unless you choose a feature that explicitly uses an external service. EVB Viewer does not upload your documents to the developer by default.',
        },
        assistant: {
            heading: 'Optional assistant services',
            body: 'Assistant features are optional. When you use an assistant backed by Codex, OpenAI, or Anthropic Claude, prompts and any content or attachments you choose to include are sent to that provider under your account and are governed by that provider’s terms and privacy policy. EVB Viewer does not sell this information.',
        },
        diagnostics: {
            heading: 'Optional Sentry error reports',
            body: 'EVB Viewer is the controller and uses Functional Software, Inc. d/b/a Sentry as its processor for optional client error reports. Desktop and browser reports are sent only with your consent. A report may contain a random Error ID, time, severity, diagnostic code, app release, operating system and runtime names and versions, EVB Viewer stack frames (file, function, line and column), and the error type and message after local paths, file names, URLs and quoted text are removed. For a native crash it records which process ended and why; the memory dump is never sent. It never contains document contents or text, local paths or logs, URLs or request data, console output, screenshots, attachments, account data, IP address, or identity. Reports are used only to diagnose crashes and product errors, never for analytics, advertising, profiling, AI, or training. Sentry stores events in the EU region for up to 90 days and may use its published subprocessors and the DPA and Standard Contractual Clauses for limited onward transfers. You can withdraw consent at any time to stop future reports. The EVB Viewer web service sends no server-side error reports.',
        },
        analytics: {
            heading: 'Analytics and technical information',
            body: 'The EVB Viewer website, the browser app and its mirror send usage statistics to Umami, which runs on our own server hosted by OVHcloud. No third-party analytics service is used. They record page paths without query strings, the referring site’s address, country and region, browser, operating system and device type, plus a few feature events: the type of document opened and how, an installer download (platform, architecture, version), and use of the install hint. Visitors are counted with a hash of the IP address and browser that resets monthly. The IP address itself is not stored, no cookies are set, and document names, paths and contents are never included. The desktop app sends one anonymous count per day: app version, operating system, architecture, distribution, and whether it is the first count that week or month. It has no identifier and can be turned off in Settings. The Chrome extension sends no analytics.',
        },
        extension: {
            heading: 'Chrome extension',
            body: 'The EVB Viewer Chrome extension opens PDF and DjVu documents in its own viewer instead of Chrome’s. When you open such a document, the extension downloads it from the site that serves it, with your browser’s cookies for that site, as Chrome would. Chrome tells the extension the address of each page a tab opens; the extension uses it only to recognize PDF and DjVu documents, requests a document only from the site it links to, following that site’s redirects as Chrome would, and never stores page addresses or shares them with anyone else. Documents are processed and kept in the extension’s storage in your browser, and Save to Downloads writes a copy to your Downloads folder. OCR language models are downloaded from GitHub the first time you use a language. The extension sends no analytics; error reports follow the Sentry section above and are sent only with your consent. Removing the extension deletes its stored documents and settings.',
        },
        settings: {
            heading: 'Settings, recent files, and updates',
            body: 'App preferences, workspace state, and recent-file references may be stored locally on your device. The desktop app may contact GitHub to check for and download software updates. Operating-system and app-store services may process additional technical information under their own policies.',
        },
        storage: {
            heading: 'Cookies and browser storage',
            body: 'EVB Viewer uses first-party cookies to remember language and theme on both the download site and the browser app, detected platform and architecture on the download site, and, in the browser app, interface scale, browser tool availability, install-hint dismissal, and a compact list of recent-file references so pages render without layout jumps. Language cookies may last up to one year, and preference and state cookies may last up to 180 days. The download site also uses an opaque, HttpOnly cohort cookie for up to 90 days to keep staged release recommendations consistent; it is not used for advertising or cross-site tracking. The browser app also uses local storage, session storage, and IndexedDB for preferences, recent-file references, workspace state, and document data you choose to retain. EVB Viewer does not set advertising or third-party cookies. You can remove cookies and browser-stored data through your browser’s site-data controls; doing so resets preferences and locally retained app data.',
        },
        retention: {
            heading: 'Retention and choices',
            body: 'Local app data remains on your device until you remove it or uninstall the app. You control which documents and attachments are opened or sent to optional assistant services. Usage statistics are kept on our server for up to 25 months and then deleted.',
        },
        contact: {
            heading: 'Contact',
            body: 'Private contact for privacy requests is currently unavailable. Do not publish personal details or Error IDs in public channels.',
        },
    },
    de: {
        seo: {
            title: 'Datenschutzerklärung',
            description:
                'Datenschutzerklärung für die Desktop- und Browser-App, die Website und optionale Assistentenfunktionen von EVB Viewer.',
        },
        hero: {
            title: 'Datenschutzerklärung',
            subtitle: 'Wie EVB Viewer Dokumente, Einstellungen, Analysedaten und optionale Assistentenfunktionen behandelt.',
            effectiveDate: 'Gültig ab 13. Dezember 2026',
        },
        documents: {
            heading: 'Dokumente und lokale Verarbeitung',
            body: 'EVB Viewer öffnet die von dir ausgewählten Dokumente. In der Desktop-App erfolgen Dokumentanzeige, OCR, Anmerkungen, Seitenoperationen und Export auf deinem Gerät. Die Browser-App verarbeitet ausgewählte Dokumente im Browser, sofern du keine Funktion wählst, die ausdrücklich einen externen Dienst nutzt. Standardmäßig lädt EVB Viewer deine Dokumente nicht zum Entwickler hoch.',
        },
        assistant: {
            heading: 'Optionale Assistentendienste',
            body: 'Assistentenfunktionen sind optional. Wenn du einen auf Codex, OpenAI oder Anthropic Claude basierenden Assistenten verwendest, werden Eingaben sowie von dir ausgewählte Inhalte oder Anhänge über dein Konto an den jeweiligen Anbieter gesendet und unterliegen dessen Bedingungen und Datenschutzerklärung. EVB Viewer verkauft diese Informationen nicht.',
        },
        diagnostics: {
            heading: 'Optionale Sentry-Fehlerberichte',
            body: 'EVB Viewer ist der Verantwortliche und nutzt Functional Software, Inc. d/b/a Sentry als Auftragsverarbeiter für optionale Fehlerberichte des Clients. Desktop- und Browserberichte werden nur mit deiner Einwilligung gesendet. Ein Bericht kann eine zufällige Fehler-ID, Zeitpunkt, Schweregrad, Diagnosecode, App-Version, Name und Version von Betriebssystem und Laufzeit, EVB-Viewer-Stackframes (Datei, Funktion, Zeile und Spalte) sowie Fehlertyp und Fehlermeldung enthalten, nachdem lokale Pfade, Dateinamen, URLs und zitierter Text entfernt wurden. Bei einem nativen Absturz wird festgehalten, welcher Prozess aus welchem Grund beendet wurde; das Speicherabbild wird nie gesendet. Er enthält niemals Dokumentinhalte oder Text, lokale Pfade oder Protokolle, URLs oder Anfragedaten, Konsolenausgaben, Bildschirmfotos, Anhänge, Kontodaten, IP-Adresse oder Identität. Die Berichte dienen nur der Diagnose von Abstürzen und Produktfehlern, nie Analyse, Werbung, Profiling, KI oder Training. Sentry speichert Ereignisse bis zu 90 Tage in der EU-Region und kann veröffentlichte Unterauftragsverarbeiter sowie den DPA und Standardvertragsklauseln für begrenzte Weiterübermittlungen nutzen. Du kannst die Einwilligung jederzeit widerrufen und damit künftige Berichte stoppen. Der EVB-Viewer-Webdienst sendet keine serverseitigen Fehlerberichte.',
        },
        analytics: {
            heading: 'Analyse- und technische Informationen',
            body: 'Die EVB-Viewer-Website, die Browser-App und ihr Mirror senden Nutzungsstatistiken an Umami, das auf unserem eigenen Server bei OVHcloud läuft. Es wird kein Analysedienst von Drittanbietern verwendet. Erfasst werden Seitenpfade ohne Abfrageparameter, die Adresse der verweisenden Website, Land und Region, Browser, Betriebssystem und Gerätetyp sowie einige Funktionsereignisse: der Typ und die Öffnungsart eines Dokuments, ein Installer-Download (Plattform, Architektur, Version) und die Nutzung des Installationshinweises. Besucher werden über einen monatlich neu erzeugten Hash aus IP-Adresse und Browser gezählt. Die IP-Adresse selbst wird nicht gespeichert, es werden keine Cookies gesetzt, und Dokumentnamen, Pfade und Inhalte werden nie übermittelt. Die Desktop-App sendet einmal täglich eine anonyme Zählung: App-Version, Betriebssystem, Architektur, Distribution und ob es die erste Zählung in dieser Woche oder diesem Monat ist. Sie enthält keine Kennung und lässt sich in den Einstellungen abschalten. Die Chrome-Erweiterung sendet keine Analysedaten.',
        },
        extension: {
            heading: 'Chrome-Erweiterung',
            body: 'Die Chrome-Erweiterung von EVB Viewer öffnet PDF- und DjVu-Dokumente in ihrem eigenen Viewer statt in dem von Chrome. Wenn du ein solches Dokument öffnest, lädt die Erweiterung es von der Website, die es bereitstellt, mit den Cookies deines Browsers für diese Website herunter, so wie Chrome es tun würde. Chrome teilt der Erweiterung die Adresse jeder Seite mit, die ein Tab öffnet; die Erweiterung nutzt sie nur, um PDF- und DjVu-Dokumente zu erkennen, fordert ein Dokument nur bei der verlinkten Website an und folgt dabei wie Chrome deren Weiterleitungen, und speichert Seitenadressen nie und gibt sie an niemanden weiter. Dokumente werden im Speicher der Erweiterung in deinem Browser verarbeitet und aufbewahrt, und „In Downloads speichern“ legt eine Kopie in deinem Download-Ordner ab. OCR-Sprachmodelle werden bei der ersten Verwendung einer Sprache von GitHub heruntergeladen. Die Erweiterung sendet keine Analysedaten; Fehlerberichte folgen dem Sentry-Abschnitt oben und werden nur mit deiner Einwilligung gesendet. Wenn du die Erweiterung entfernst, werden ihre gespeicherten Dokumente und Einstellungen gelöscht.',
        },
        settings: {
            heading: 'Einstellungen, zuletzt verwendete Dateien und Updates',
            body: 'App-Einstellungen, Arbeitsbereichszustand und Verweise auf zuletzt verwendete Dateien können lokal auf deinem Gerät gespeichert werden. Die Desktop-App kann GitHub kontaktieren, um Softwareupdates zu suchen und herunterzuladen. Betriebssystem- und App-Store-Dienste können nach ihren eigenen Richtlinien weitere technische Informationen verarbeiten.',
        },
        storage: {
            heading: 'Cookies und Browserspeicher',
            body: 'EVB Viewer verwendet eigene Cookies, um Sprache und Design sowohl auf der Download-Website als auch in der Browser-App, die erkannte Plattform und Architektur auf der Download-Website sowie in der Browser-App die Skalierung der Oberfläche, die Verfügbarkeit von Browser-Werkzeugen, den ausgeblendeten Installationshinweis und eine kompakte Liste zuletzt verwendeter Dateien zu speichern, damit Seiten ohne Layoutsprünge gerendert werden. Sprach-Cookies können bis zu ein Jahr und Einstellungs- sowie Status-Cookies bis zu 180 Tage gespeichert werden. Die Download-Website verwendet außerdem bis zu 90 Tage lang ein undurchsichtiges HttpOnly-Kohorten-Cookie, damit Empfehlungen bei gestaffelten Veröffentlichungen konsistent bleiben; es wird weder für Werbung noch für websiteübergreifendes Tracking eingesetzt. Die Browser-App verwendet außerdem lokalen Speicher, Sitzungsspeicher und IndexedDB für Einstellungen, Verweise auf zuletzt verwendete Dateien, den Arbeitsbereichszustand und von dir zur Aufbewahrung ausgewählte Dokumentdaten. EVB Viewer setzt keine Werbe- oder Drittanbieter-Cookies. Cookies und gespeicherte Browserdaten kannst du über die Website-Datenverwaltung deines Browsers löschen; dadurch werden Einstellungen und lokal gespeicherte App-Daten zurückgesetzt.',
        },
        retention: {
            heading: 'Aufbewahrung und Wahlmöglichkeiten',
            body: 'Lokale App-Daten verbleiben auf deinem Gerät, bis du sie entfernst oder die App deinstallierst. Du entscheidest, welche Dokumente und Anhänge geöffnet oder an optionale Assistentendienste gesendet werden. Nutzungsstatistiken werden auf unserem Server bis zu 25 Monate gespeichert und anschließend gelöscht.',
        },
        contact: {
            heading: 'Kontakt',
            body: 'Ein privater Kontakt für Datenschutzanfragen ist derzeit nicht verfügbar. Veröffentliche keine persönlichen Daten oder Fehler-IDs in öffentlichen Kanälen.',
        },
    },
    es: {
        seo: {
            title: 'Política de privacidad',
            description:
                'Política de privacidad de la aplicación de escritorio, la aplicación web, el sitio y las funciones opcionales de asistente de EVB Viewer.',
        },
        hero: {
            title: 'Política de privacidad',
            subtitle:
                'Cómo gestiona EVB Viewer los documentos, la configuración, los datos analíticos y las funciones opcionales de asistente.',
            effectiveDate: 'En vigor desde el 13 de diciembre de 2026',
        },
        documents: {
            heading: 'Documentos y procesamiento local',
            body: 'EVB Viewer abre los documentos que seleccionas. En la aplicación de escritorio, la visualización, el OCR, las anotaciones, las operaciones de página y la exportación se realizan en tu dispositivo. La aplicación web procesa los documentos seleccionados en el navegador, salvo que elijas una función que use expresamente un servicio externo. De forma predeterminada, EVB Viewer no sube tus documentos al desarrollador.',
        },
        assistant: {
            heading: 'Servicios opcionales de asistente',
            body: 'Las funciones de asistente son opcionales. Cuando utilizas un asistente basado en Codex, OpenAI o Anthropic Claude, las instrucciones y el contenido o los archivos adjuntos que decidas incluir se envían a ese proveedor mediante tu cuenta y se rigen por sus condiciones y política de privacidad. EVB Viewer no vende esta información.',
        },
        diagnostics: {
            heading: 'Informes de errores opcionales de Sentry',
            body: 'EVB Viewer es el responsable del tratamiento y utiliza Functional Software, Inc. d/b/a Sentry como encargado para los informes opcionales de errores del cliente. Los informes del escritorio y del navegador se envían solo con tu consentimiento. Un informe puede incluir un Error ID aleatorio, fecha y hora, gravedad, código de diagnóstico, versión de la aplicación, nombre y versión del sistema operativo y del entorno, marcos de pila de EVB Viewer (archivo, función, línea y columna) y el tipo y el mensaje del error después de eliminar rutas locales, nombres de archivo, URL y texto entre comillas. En un fallo nativo registra qué proceso terminó y por qué; el volcado de memoria nunca se envía. Nunca incluye documentos o texto, rutas o registros locales, URL o datos de solicitudes, salida de consola, capturas de pantalla, adjuntos, datos de cuenta, dirección IP ni identidad. Se usa solo para diagnosticar fallos y errores del producto, nunca para análisis, publicidad, perfiles, IA o entrenamiento. Sentry conserva los eventos hasta 90 días en la región de la UE y puede usar sus subencargados publicados y el DPA y las Cláusulas Contractuales Tipo para transferencias ulteriores limitadas. Puedes retirar el consentimiento en cualquier momento para detener futuros informes. El servicio web de EVB Viewer no envía informes de errores del servidor.',
        },
        analytics: {
            heading: 'Datos analíticos e información técnica',
            body: 'El sitio web de EVB Viewer, la aplicación web y su réplica envían estadísticas de uso a Umami, que se ejecuta en nuestro propio servidor alojado en OVHcloud. No se utiliza ningún servicio de analítica de terceros. Se registran rutas de páginas sin parámetros de consulta, la dirección del sitio de referencia, el país y la región, el navegador, el sistema operativo y el tipo de dispositivo, además de algunos eventos de funciones: el tipo de documento abierto y cómo se abrió, la descarga de un instalador (plataforma, arquitectura, versión) y el uso del aviso de instalación. Los visitantes se cuentan mediante un hash de la dirección IP y del navegador que se renueva cada mes. La dirección IP en sí no se guarda, no se instalan cookies y nunca se incluyen nombres, rutas ni contenido de documentos. La aplicación de escritorio envía un recuento anónimo al día: versión de la aplicación, sistema operativo, arquitectura, distribución y si es el primer recuento de esa semana o mes. No contiene ningún identificador y puede desactivarse en Configuración. La extensión de Chrome no envía datos analíticos.',
        },
        extension: {
            heading: 'Extensión de Chrome',
            body: 'La extensión de Chrome de EVB Viewer abre documentos PDF y DjVu en su propio visor en lugar del de Chrome. Cuando abres uno de estos documentos, la extensión lo descarga del sitio que lo ofrece, con las cookies de tu navegador para ese sitio, igual que lo haría Chrome. Chrome comunica a la extensión la dirección de cada página que abre una pestaña; la extensión la usa solo para reconocer documentos PDF y DjVu, solicita cada documento únicamente al sitio enlazado, siguiendo sus redirecciones como lo haría Chrome, y nunca guarda las direcciones de las páginas ni las comparte con nadie. Los documentos se procesan y se conservan en el almacenamiento de la extensión en tu navegador, y Guardar en Descargas escribe una copia en tu carpeta de descargas. Los modelos de idioma de OCR se descargan de GitHub la primera vez que usas un idioma. La extensión no envía analíticas; los informes de errores siguen la sección de Sentry anterior y solo se envían con tu consentimiento. Al quitar la extensión se eliminan sus documentos y ajustes guardados.',
        },
        settings: {
            heading: 'Configuración, archivos recientes y actualizaciones',
            body: 'Las preferencias de la aplicación, el estado del espacio de trabajo y las referencias a archivos recientes pueden almacenarse localmente en tu dispositivo. La aplicación de escritorio puede contactar con GitHub para buscar y descargar actualizaciones. El sistema operativo y los servicios de la tienda de aplicaciones pueden tratar información técnica adicional conforme a sus propias políticas.',
        },
        storage: {
            heading: 'Cookies y almacenamiento del navegador',
            body: 'EVB Viewer utiliza cookies propias para recordar el idioma y el tema tanto en el sitio de descargas como en la aplicación web, la plataforma y arquitectura detectadas en el sitio de descargas y, en la aplicación web, la escala de la interfaz, la disponibilidad de herramientas del navegador, el cierre del aviso de instalación y una lista compacta de referencias a archivos recientes para que las páginas se rendericen sin saltos de diseño. Las cookies de idioma pueden durar hasta un año y las cookies de preferencias y estado hasta 180 días. El sitio de descargas también utiliza durante un máximo de 90 días una cookie de cohorte opaca y HttpOnly para mantener coherentes las recomendaciones durante los lanzamientos graduales; no se utiliza para publicidad ni seguimiento entre sitios. La aplicación web también utiliza almacenamiento local, almacenamiento de sesión e IndexedDB para preferencias, referencias a archivos recientes, estado del espacio de trabajo y datos de documentos que decidas conservar. EVB Viewer no instala cookies publicitarias ni de terceros. Puedes eliminar las cookies y los datos almacenados por el navegador mediante los controles de datos de sitios del navegador; al hacerlo se restablecen las preferencias y los datos locales de la aplicación.',
        },
        retention: {
            heading: 'Conservación y opciones',
            body: 'Los datos locales de la aplicación permanecen en tu dispositivo hasta que los eliminas o desinstalas la aplicación. Tú controlas qué documentos y archivos adjuntos se abren o se envían a los servicios opcionales de asistente. Las estadísticas de uso se conservan en nuestro servidor durante un máximo de 25 meses y luego se eliminan.',
        },
        contact: {
            heading: 'Contacto',
            body: 'Actualmente no hay disponible un canal privado para las solicitudes de privacidad. No publiques datos personales ni Error ID en canales públicos.',
        },
    },
    fr: {
        seo: {
            title: 'Politique de confidentialité',
            description:
                'Politique de confidentialité de l’application de bureau, de l’application web, du site et des fonctions d’assistant optionnelles d’EVB Viewer.',
        },
        hero: {
            title: 'Politique de confidentialité',
            subtitle:
                'Comment EVB Viewer traite les documents, les réglages, les données analytiques et les fonctions d’assistant optionnelles.',
            effectiveDate: 'En vigueur le 13 décembre 2026',
        },
        documents: {
            heading: 'Documents et traitement local',
            body: 'EVB Viewer ouvre les documents que vous sélectionnez. Dans l’application de bureau, la consultation, l’OCR, les annotations, les opérations sur les pages et l’export sont effectués sur votre appareil. L’application web traite les documents sélectionnés dans votre navigateur, sauf si vous choisissez une fonction qui utilise explicitement un service externe. Par défaut, EVB Viewer ne transmet pas vos documents au développeur.',
        },
        assistant: {
            heading: 'Services d’assistant optionnels',
            body: 'Les fonctions d’assistant sont optionnelles. Lorsque vous utilisez un assistant reposant sur Codex, OpenAI ou Anthropic Claude, les requêtes ainsi que le contenu ou les pièces jointes que vous choisissez d’inclure sont envoyés à ce fournisseur avec votre compte et relèvent de ses conditions et de sa politique de confidentialité. EVB Viewer ne vend pas ces informations.',
        },
        diagnostics: {
            heading: 'Rapports d’erreur Sentry facultatifs',
            body: 'EVB Viewer est le responsable du traitement et utilise Functional Software, Inc. d/b/a Sentry comme sous-traitant pour les rapports d’erreur facultatifs du client. Les rapports de l’application de bureau et du navigateur ne sont envoyés qu’avec votre consentement. Un rapport peut contenir un Error ID aléatoire, la date, la gravité, un code de diagnostic, la version de l’application, le nom et la version du système d’exploitation et de l’environnement d’exécution, les cadres de pile d’EVB Viewer (fichier, fonction, ligne et colonne) ainsi que le type et le message de l’erreur une fois retirés les chemins locaux, noms de fichiers, URL et textes entre guillemets. Pour un plantage natif, il indique quel processus s’est arrêté et pourquoi ; le vidage mémoire n’est jamais envoyé. Il ne contient jamais de document ou de texte, de chemin ou journal local, d’URL ou donnée de requête, de sortie de console, de capture d’écran, de pièce jointe, de donnée de compte, d’adresse IP ou d’identité. Il sert uniquement à diagnostiquer les plantages et erreurs du produit, jamais à l’analyse, la publicité, au profilage, à l’IA ou à l’entraînement. Sentry conserve les événements jusqu’à 90 jours dans la région UE et peut recourir à ses sous-traitants publiés ainsi qu’au DPA et aux clauses contractuelles types pour des transferts ultérieurs limités. Vous pouvez retirer votre consentement à tout moment. Le service web EVB Viewer n’envoie aucun rapport d’erreur côté serveur.',
        },
        analytics: {
            heading: 'Données analytiques et techniques',
            body: 'Le site web d’EVB Viewer, l’application web et son miroir envoient des statistiques d’utilisation à Umami, qui fonctionne sur notre propre serveur hébergé par OVHcloud. Aucun service d’analyse tiers n’est utilisé. Ils enregistrent les chemins de pages sans paramètres de requête, l’adresse du site référent, le pays et la région, le navigateur, le système d’exploitation et le type d’appareil, ainsi que quelques événements de fonctionnalités : le type de document ouvert et la manière dont il a été ouvert, le téléchargement d’un programme d’installation (plateforme, architecture, version) et l’utilisation de l’invite d’installation. Les visiteurs sont comptés au moyen d’un hachage de l’adresse IP et du navigateur renouvelé chaque mois. L’adresse IP elle-même n’est pas conservée, aucun cookie n’est déposé et les noms, chemins et contenus des documents ne sont jamais inclus. L’application de bureau envoie un comptage anonyme par jour : version de l’application, système d’exploitation, architecture, distribution et s’il s’agit du premier comptage de la semaine ou du mois. Il ne comporte aucun identifiant et peut être désactivé dans les réglages. L’extension Chrome n’envoie aucune donnée analytique.',
        },
        extension: {
            heading: 'Extension Chrome',
            body: 'L’extension Chrome d’EVB Viewer ouvre les documents PDF et DjVu dans sa propre visionneuse au lieu de celle de Chrome. Lorsque vous ouvrez un tel document, l’extension le télécharge depuis le site qui le fournit, avec les cookies de votre navigateur pour ce site, comme le ferait Chrome. Chrome communique à l’extension l’adresse de chaque page qu’un onglet ouvre ; l’extension s’en sert uniquement pour reconnaître les documents PDF et DjVu, ne demande un document qu’au site vers lequel pointe le lien, en suivant ses redirections comme le ferait Chrome, et ne conserve jamais les adresses des pages ni ne les partage avec qui que ce soit. Les documents sont traités et conservés dans le stockage de l’extension, dans votre navigateur, et « Enregistrer dans Téléchargements » écrit une copie dans votre dossier Téléchargements. Les modèles de langue OCR sont téléchargés depuis GitHub la première fois que vous utilisez une langue. L’extension n’envoie aucune donnée d’analyse ; les rapports d’erreur suivent la section Sentry ci-dessus et ne sont envoyés qu’avec votre consentement. Supprimer l’extension efface ses documents et réglages enregistrés.',
        },
        settings: {
            heading: 'Réglages, fichiers récents et mises à jour',
            body: 'Les préférences de l’application, l’état de l’espace de travail et les références aux fichiers récents peuvent être stockés localement sur votre appareil. L’application de bureau peut contacter GitHub pour rechercher et télécharger des mises à jour. Le système d’exploitation et les services de la boutique d’applications peuvent traiter d’autres données techniques selon leurs propres politiques.',
        },
        storage: {
            heading: 'Cookies et stockage du navigateur',
            body: 'EVB Viewer utilise des cookies internes pour mémoriser la langue et le thème à la fois sur le site de téléchargement et dans l’application web, la plateforme et l’architecture détectées sur le site de téléchargement et, dans l’application web, l’échelle de l’interface, la disponibilité des outils du navigateur, la fermeture de l’invite d’installation et une liste compacte des fichiers récents afin d’afficher les pages sans décalage de mise en page. Les cookies de langue peuvent être conservés jusqu’à un an et les cookies de préférences et d’état jusqu’à 180 jours. Le site de téléchargement utilise également pendant 90 jours au maximum un cookie de cohorte opaque et HttpOnly afin de maintenir la cohérence des recommandations lors des déploiements progressifs ; il n’est pas utilisé à des fins publicitaires ni pour le suivi intersite. L’application web utilise également le stockage local, le stockage de session et IndexedDB pour les préférences, les références aux fichiers récents, l’état de l’espace de travail et les données de documents que vous choisissez de conserver. EVB Viewer ne dépose aucun cookie publicitaire ou tiers. Vous pouvez supprimer les cookies et les données stockées par le navigateur depuis les contrôles de données de site de votre navigateur ; cette opération réinitialise les préférences et les données locales de l’application.',
        },
        retention: {
            heading: 'Conservation et choix',
            body: 'Les données locales de l’application restent sur votre appareil jusqu’à ce que vous les supprimiez ou désinstalliez l’application. Vous choisissez les documents et pièces jointes ouverts ou envoyés aux services d’assistant optionnels. Les statistiques d’utilisation sont conservées sur notre serveur pendant 25 mois au maximum, puis supprimées.',
        },
        contact: {
            heading: 'Contact',
            body: 'Aucun contact privé pour les demandes relatives à la confidentialité n’est actuellement disponible. Ne publiez pas de données personnelles ni d’Error ID sur des canaux publics.',
        },
    },
    it: {
        seo: {
            title: 'Informativa sulla privacy',
            description:
                'Informativa sulla privacy per l’app desktop, l’app browser, il sito e le funzionalità opzionali dell’assistente di EVB Viewer.',
        },
        hero: {
            title: 'Informativa sulla privacy',
            subtitle: 'Come EVB Viewer gestisce documenti, impostazioni, dati analitici e funzionalità opzionali dell’assistente.',
            effectiveDate: 'In vigore dal 13 dicembre 2026',
        },
        documents: {
            heading: 'Documenti ed elaborazione locale',
            body: 'EVB Viewer apre i documenti selezionati da te. Nell’app desktop, visualizzazione, OCR, annotazioni, operazioni sulle pagine ed esportazione avvengono sul tuo dispositivo. L’app browser elabora i documenti selezionati nel browser, a meno che tu non scelga una funzionalità che usa esplicitamente un servizio esterno. Per impostazione predefinita, EVB Viewer non carica i tuoi documenti presso lo sviluppatore.',
        },
        assistant: {
            heading: 'Servizi opzionali dell’assistente',
            body: 'Le funzionalità dell’assistente sono opzionali. Quando utilizzi un assistente basato su Codex, OpenAI o Anthropic Claude, le richieste e gli eventuali contenuti o allegati che scegli di includere vengono inviati a quel fornitore tramite il tuo account e sono regolati dai suoi termini e dalla sua informativa sulla privacy. EVB Viewer non vende queste informazioni.',
        },
        diagnostics: {
            heading: 'Report di errore Sentry opzionali',
            body: 'EVB Viewer è il titolare del trattamento e usa Functional Software, Inc. d/b/a Sentry come responsabile per i report di errore opzionali del client. I report desktop e browser vengono inviati solo con il tuo consenso. Un report può contenere un Error ID casuale, data e ora, gravità, codice diagnostico, versione dell’app, nome e versione del sistema operativo e del runtime, frame dello stack di EVB Viewer (file, funzione, riga e colonna) e il tipo e il messaggio dell’errore dopo la rimozione di percorsi locali, nomi di file, URL e testo tra virgolette. In caso di arresto anomalo nativo registra quale processo è terminato e perché; il dump della memoria non viene mai inviato. Non contiene mai documenti o testo, percorsi o registri locali, URL o dati della richiesta, output della console, screenshot, allegati, dati dell’account, indirizzo IP o identità. Serve solo a diagnosticare arresti anomali ed errori del prodotto, mai per analisi, pubblicità, profilazione, IA o addestramento. Sentry conserva gli eventi per un massimo di 90 giorni nella regione UE e può usare i sub-responsabili pubblicati e il DPA e le Clausole Contrattuali Standard per trasferimenti successivi limitati. Puoi revocare il consenso in qualsiasi momento. Il servizio web di EVB Viewer non invia report di errore lato server.',
        },
        analytics: {
            heading: 'Dati analitici e informazioni tecniche',
            body: 'Il sito web di EVB Viewer, l’app browser e il suo mirror inviano statistiche di utilizzo a Umami, in esecuzione sul nostro server ospitato da OVHcloud. Non viene utilizzato alcun servizio di analisi di terze parti. Registrano i percorsi delle pagine senza parametri di query, l’indirizzo del sito di provenienza, paese e regione, browser, sistema operativo e tipo di dispositivo, oltre ad alcuni eventi delle funzionalità: il tipo di documento aperto e come è stato aperto, il download di un programma di installazione (piattaforma, architettura, versione) e l’uso del suggerimento di installazione. I visitatori vengono conteggiati con un hash dell’indirizzo IP e del browser che si rinnova ogni mese. L’indirizzo IP non viene memorizzato, non vengono impostati cookie e nomi, percorsi e contenuti dei documenti non vengono mai inclusi. L’app desktop invia un conteggio anonimo al giorno: versione dell’app, sistema operativo, architettura, distribuzione e se si tratta del primo conteggio della settimana o del mese. Non contiene alcun identificativo e può essere disattivato nelle Impostazioni. L’estensione per Chrome non invia dati analitici.',
        },
        extension: {
            heading: 'Estensione per Chrome',
            body: 'L’estensione per Chrome di EVB Viewer apre i documenti PDF e DjVu nel proprio visualizzatore invece che in quello di Chrome. Quando apri uno di questi documenti, l’estensione lo scarica dal sito che lo fornisce, con i cookie del tuo browser per quel sito, come farebbe Chrome. Chrome comunica all’estensione l’indirizzo di ogni pagina aperta in una scheda; l’estensione lo usa solo per riconoscere i documenti PDF e DjVu, richiede un documento solo al sito collegato, seguendone i reindirizzamenti come farebbe Chrome, e non salva mai gli indirizzi delle pagine né li condivide con nessuno. I documenti vengono elaborati e conservati nello spazio di archiviazione dell’estensione nel tuo browser, e Salva in Download ne scrive una copia nella cartella Download. I modelli linguistici OCR vengono scaricati da GitHub la prima volta che usi una lingua. L’estensione non invia dati analitici; le segnalazioni di errore seguono la sezione Sentry qui sopra e vengono inviate solo con il tuo consenso. Rimuovendo l’estensione si eliminano i documenti e le impostazioni salvati.',
        },
        settings: {
            heading: 'Impostazioni, file recenti e aggiornamenti',
            body: 'Le preferenze dell’app, lo stato dell’area di lavoro e i riferimenti ai file recenti possono essere archiviati localmente sul tuo dispositivo. L’app desktop può contattare GitHub per cercare e scaricare aggiornamenti software. Il sistema operativo e i servizi dello store possono elaborare ulteriori informazioni tecniche secondo le proprie politiche.',
        },
        storage: {
            heading: 'Cookie e archiviazione del browser',
            body: 'EVB Viewer utilizza cookie proprietari per ricordare la lingua e il tema sia sul sito di download sia nell’app browser, la piattaforma e l’architettura rilevate sul sito di download e, nell’app browser, la scala dell’interfaccia, la disponibilità degli strumenti del browser, la chiusura del suggerimento di installazione e un elenco compatto dei riferimenti ai file recenti così che le pagine vengano renderizzate senza salti di layout. I cookie della lingua possono durare fino a un anno e i cookie di preferenze e stato fino a 180 giorni. Il sito di download utilizza inoltre per un massimo di 90 giorni un cookie di coorte opaco e HttpOnly per mantenere coerenti i suggerimenti durante i rilasci graduali; non viene usato per pubblicità o tracciamento tra siti. L’app browser utilizza inoltre archiviazione locale, archiviazione di sessione e IndexedDB per preferenze, riferimenti ai file recenti, stato dell’area di lavoro e dati dei documenti che scegli di conservare. EVB Viewer non imposta cookie pubblicitari o di terze parti. Puoi eliminare cookie e dati memorizzati dal browser tramite i controlli dei dati dei siti del browser; questa operazione reimposta le preferenze e i dati locali dell’app.',
        },
        retention: {
            heading: 'Conservazione e scelte',
            body: 'I dati locali dell’app rimangono sul dispositivo finché non li rimuovi o disinstalli l’app. Sei tu a decidere quali documenti e allegati aprire o inviare ai servizi opzionali dell’assistente. Le statistiche di utilizzo sono conservate sul nostro server per un massimo di 25 mesi e poi eliminate.',
        },
        contact: {
            heading: 'Contatti',
            body: 'Al momento non è disponibile un contatto privato per le richieste relative alla privacy. Non pubblicare dati personali o Error ID nei canali pubblici.',
        },
    },
    nl: {
        seo: {
            title: 'Privacybeleid',
            description: 'Privacybeleid voor de desktop-app, browser-app, website en optionele assistentfuncties van EVB Viewer.',
        },
        hero: {
            title: 'Privacybeleid',
            subtitle: 'Hoe EVB Viewer omgaat met documenten, instellingen, analysegegevens en optionele assistentfuncties.',
            effectiveDate: 'Van kracht vanaf 13 december 2026',
        },
        documents: {
            heading: 'Documenten en lokale verwerking',
            body: 'EVB Viewer opent documenten die je zelf selecteert. In de desktop-app worden documentweergave, OCR, annotaties, paginabewerkingen en export op je apparaat uitgevoerd. De browser-app verwerkt geselecteerde documenten in je browser, tenzij je een functie kiest die uitdrukkelijk een externe dienst gebruikt. EVB Viewer uploadt je documenten standaard niet naar de ontwikkelaar.',
        },
        assistant: {
            heading: 'Optionele assistentdiensten',
            body: 'Assistentfuncties zijn optioneel. Wanneer je een assistent gebruikt die is gebaseerd op Codex, OpenAI of Anthropic Claude, worden prompts en alle inhoud of bijlagen die je kiest via je account naar die aanbieder gestuurd en vallen ze onder de voorwaarden en het privacybeleid van die aanbieder. EVB Viewer verkoopt deze informatie niet.',
        },
        diagnostics: {
            heading: 'Optionele Sentry-foutrapporten',
            body: 'EVB Viewer is de verwerkingsverantwoordelijke en gebruikt Functional Software, Inc. d/b/a Sentry als verwerker voor optionele foutrapporten van de client. Desktop- en browserrapporten worden alleen met je toestemming verzonden. Een rapport kan een willekeurige Error ID, tijd, ernst, diagnostische code, appversie, naam en versie van besturingssysteem en runtime, stackframes van EVB Viewer (bestand, functie, regel en kolom) en het fouttype en de foutmelding bevatten nadat lokale paden, bestandsnamen, URL’s en geciteerde tekst zijn verwijderd. Bij een native crash legt het vast welk proces is gestopt en waarom; de geheugendump wordt nooit verzonden. Het bevat nooit documenten of tekst, lokale paden of logboeken, URL’s of aanvraaggegevens, console-uitvoer, schermafbeeldingen, bijlagen, accountgegevens, IP-adres of identiteit. Rapporten worden alleen gebruikt om crashes en productfouten op te lossen, nooit voor analyse, advertenties, profilering, AI of training. Sentry bewaart gebeurtenissen maximaal 90 dagen in de EU-regio en kan zijn gepubliceerde subverwerkers en de DPA en standaardcontractbepalingen gebruiken voor beperkte doorgiften. Je kunt je toestemming altijd intrekken. De webdienst van EVB Viewer verstuurt geen foutrapporten vanaf de server.',
        },
        analytics: {
            heading: 'Analyse- en technische gegevens',
            body: 'De website, de browser-app en de mirror van EVB Viewer verzenden gebruiksstatistieken naar Umami, dat draait op onze eigen server bij OVHcloud. Er wordt geen externe analysedienst gebruikt. Ze registreren paginapaden zonder queryparameters, het adres van de verwijzende site, land en regio, browser, besturingssysteem en apparaattype, plus enkele functiegebeurtenissen: het type geopend document en hoe het is geopend, het downloaden van een installatieprogramma (platform, architectuur, versie) en het gebruik van de installatietip. Bezoekers worden geteld met een hash van het IP-adres en de browser die maandelijks wordt vernieuwd. Het IP-adres zelf wordt niet opgeslagen, er worden geen cookies geplaatst en documentnamen, paden en inhoud worden nooit meegestuurd. De desktop-app verzendt één anonieme telling per dag: appversie, besturingssysteem, architectuur, distributie en of dit de eerste telling van die week of maand is. Deze bevat geen identificatiecode en kan in Instellingen worden uitgeschakeld. De Chrome-extensie verstuurt geen analysegegevens.',
        },
        extension: {
            heading: 'Chrome-extensie',
            body: 'De Chrome-extensie van EVB Viewer opent PDF- en DjVu-documenten in een eigen viewer in plaats van die van Chrome. Wanneer je zo’n document opent, downloadt de extensie het van de site die het aanbiedt, met de cookies van je browser voor die site, zoals Chrome dat zou doen. Chrome geeft de extensie het adres van elke pagina die een tabblad opent; de extensie gebruikt dat alleen om PDF- en DjVu-documenten te herkennen, vraagt een document alleen op bij de gelinkte site en volgt daarbij net als Chrome de doorverwijzingen, en slaat paginaadressen nooit op en deelt ze met niemand. Documenten worden verwerkt en bewaard in de opslag van de extensie in je browser, en Opslaan in Downloads schrijft een kopie naar je map Downloads. OCR-taalmodellen worden van GitHub gedownload wanneer je een taal voor het eerst gebruikt. De extensie verstuurt geen analysegegevens; foutrapporten volgen de Sentry-sectie hierboven en worden alleen met je toestemming verstuurd. Als je de extensie verwijdert, worden de opgeslagen documenten en instellingen gewist.',
        },
        settings: {
            heading: 'Instellingen, recente bestanden en updates',
            body: 'Appvoorkeuren, de status van de werkruimte en verwijzingen naar recente bestanden kunnen lokaal op je apparaat worden opgeslagen. De desktop-app kan GitHub benaderen om software-updates te controleren en te downloaden. Het besturingssysteem en appstorediensten kunnen aanvullende technische gegevens verwerken volgens hun eigen beleid.',
        },
        storage: {
            heading: 'Cookies en browseropslag',
            body: 'EVB Viewer gebruikt eigen cookies om de taal en het thema op zowel de downloadsite als in de browser-app, het gedetecteerde platform en de architectuur op de downloadsite en, in de browser-app, de interfaceschaal, de beschikbaarheid van browserhulpmiddelen, het sluiten van de installatietip en een compacte lijst met verwijzingen naar recente bestanden te onthouden zodat pagina’s zonder lay-outverspringingen worden weergegeven. Taalcookies kunnen maximaal één jaar worden bewaard en voorkeurs- en statuscookies maximaal 180 dagen. De downloadsite gebruikt daarnaast maximaal 90 dagen een ondoorzichtige HttpOnly-cohortcookie om aanbevelingen tijdens gefaseerde releases consistent te houden; deze wordt niet gebruikt voor advertenties of tracking tussen websites. De browser-app gebruikt daarnaast lokale opslag, sessieopslag en IndexedDB voor voorkeuren, verwijzingen naar recente bestanden, de status van de werkruimte en documentgegevens die je wilt bewaren. EVB Viewer plaatst geen advertentiecookies of cookies van derden. Je kunt cookies en door de browser opgeslagen gegevens verwijderen via de instellingen voor websitegegevens van je browser; hierdoor worden voorkeuren en lokaal opgeslagen appgegevens gewist.',
        },
        retention: {
            heading: 'Bewaartermijnen en keuzes',
            body: 'Lokale appgegevens blijven op je apparaat totdat je ze verwijdert of de app deïnstalleert. Je bepaalt zelf welke documenten en bijlagen worden geopend of naar optionele assistentdiensten worden gestuurd. Gebruiksstatistieken worden maximaal 25 maanden op onze server bewaard en daarna verwijderd.',
        },
        contact: {
            heading: 'Contact',
            body: 'Een privékanaal voor privacyverzoeken is momenteel niet beschikbaar. Plaats geen persoonsgegevens of Error ID’s in openbare kanalen.',
        },
    },
    pt: {
        seo: {
            title: 'Política de privacidade',
            description:
                'Política de privacidade da aplicação desktop, da aplicação no navegador, do site e das funcionalidades opcionais do assistente do EVB Viewer.',
        },
        hero: {
            title: 'Política de privacidade',
            subtitle: 'Como o EVB Viewer trata documentos, definições, dados analíticos e funcionalidades opcionais do assistente.',
            effectiveDate: 'Em vigor desde 13 de dezembro de 2026',
        },
        documents: {
            heading: 'Documentos e processamento local',
            body: 'O EVB Viewer abre os documentos que selecionar. Na aplicação desktop, a visualização, o OCR, as anotações, as operações de página e a exportação são efetuados no seu dispositivo. A aplicação no navegador processa os documentos selecionados no navegador, exceto se escolher uma funcionalidade que utilize explicitamente um serviço externo. Por predefinição, o EVB Viewer não envia os seus documentos para o programador.',
        },
        assistant: {
            heading: 'Serviços opcionais do assistente',
            body: 'As funcionalidades do assistente são opcionais. Quando utiliza um assistente baseado no Codex, OpenAI ou Anthropic Claude, os pedidos e qualquer conteúdo ou anexo que decida incluir são enviados a esse fornecedor através da sua conta e regem-se pelos respetivos termos e política de privacidade. O EVB Viewer não vende estas informações.',
        },
        diagnostics: {
            heading: 'Relatórios de erros opcionais do Sentry',
            body: 'O EVB Viewer é o responsável pelo tratamento e utiliza a Functional Software, Inc. d/b/a Sentry como subcontratante para relatórios opcionais de erros do cliente. Os relatórios da aplicação desktop e do navegador só são enviados com o seu consentimento. Um relatório pode conter um Error ID aleatório, data e hora, gravidade, código de diagnóstico, versão da aplicação, nome e versão do sistema operativo e do ambiente de execução, quadros da pilha do EVB Viewer (ficheiro, função, linha e coluna) e o tipo e a mensagem do erro depois de removidos caminhos locais, nomes de ficheiros, URLs e texto entre aspas. Numa falha nativa, regista que processo terminou e porquê; o despejo de memória nunca é enviado. Nunca contém documentos ou texto, caminhos ou registos locais, URLs ou dados do pedido, saída da consola, capturas de ecrã, anexos, dados da conta, endereço IP ou identidade. Serve apenas para diagnosticar falhas e erros do produto, nunca para análise, publicidade, definição de perfis, IA ou treino. O Sentry conserva eventos por até 90 dias na região da UE e pode utilizar os subcontratantes publicados e o DPA e as Cláusulas Contratuais-Tipo para transferências ulteriores limitadas. Pode retirar o consentimento a qualquer momento. O serviço web do EVB Viewer não envia relatórios de erros do servidor.',
        },
        analytics: {
            heading: 'Dados analíticos e informações técnicas',
            body: 'O site do EVB Viewer, a aplicação no navegador e o seu espelho enviam estatísticas de utilização para o Umami, alojado no nosso próprio servidor na OVHcloud. Não é utilizado nenhum serviço de análise de terceiros. Estes registam caminhos de páginas sem parâmetros de consulta, o endereço do site referenciador, país e região, navegador, sistema operativo e tipo de dispositivo, além de alguns eventos de funcionalidades: o tipo de documento aberto e como foi aberto, a transferência de um instalador (plataforma, arquitetura, versão) e a utilização da sugestão de instalação. Os visitantes são contados com um hash do endereço IP e do navegador que é renovado mensalmente. O endereço IP em si não é guardado, não são definidos cookies e os nomes, caminhos e conteúdos dos documentos nunca são incluídos. A aplicação para computador envia uma contagem anónima por dia: versão da aplicação, sistema operativo, arquitetura, distribuição e se é a primeira contagem dessa semana ou mês. Não contém qualquer identificador e pode ser desativada nas Definições. A extensão para o Chrome não envia dados analíticos.',
        },
        extension: {
            heading: 'Extensão para o Chrome',
            body: 'A extensão do EVB Viewer para o Chrome abre documentos PDF e DjVu no seu próprio visualizador em vez do visualizador do Chrome. Quando abre um destes documentos, a extensão transfere-o do site que o disponibiliza, com os cookies do seu navegador para esse site, tal como o Chrome faria. O Chrome comunica à extensão o endereço de cada página que um separador abre; a extensão usa-o apenas para reconhecer documentos PDF e DjVu, pede cada documento apenas ao site indicado pela ligação, seguindo os redirecionamentos como o Chrome faria, e nunca guarda os endereços das páginas nem os partilha com ninguém. Os documentos são processados e mantidos no armazenamento da extensão no seu navegador, e Guardar em Transferências escreve uma cópia na sua pasta de transferências. Os modelos de idioma de OCR são transferidos do GitHub da primeira vez que usa um idioma. A extensão não envia dados de análise; os relatórios de erros seguem a secção do Sentry acima e só são enviados com o seu consentimento. Remover a extensão apaga os documentos e as definições guardados.',
        },
        settings: {
            heading: 'Definições, ficheiros recentes e atualizações',
            body: 'As preferências da aplicação, o estado da área de trabalho e as referências a ficheiros recentes podem ser armazenados localmente no seu dispositivo. A aplicação desktop pode contactar o GitHub para procurar e transferir atualizações. O sistema operativo e os serviços da loja de aplicações podem processar informações técnicas adicionais segundo as respetivas políticas.',
        },
        storage: {
            heading: 'Cookies e armazenamento do navegador',
            body: 'O EVB Viewer utiliza cookies próprios para memorizar o idioma e o tema tanto no site de transferências como na aplicação no navegador, a plataforma e a arquitetura detetadas no site de transferências e, na aplicação no navegador, a escala da interface, a disponibilidade das ferramentas do navegador, a dispensa da sugestão de instalação e uma lista compacta de referências a ficheiros recentes para que as páginas sejam apresentadas sem saltos de esquema. Os cookies de idioma podem durar até um ano e os cookies de preferências e estado até 180 dias. O site de transferências também utiliza durante um máximo de 90 dias um cookie de coorte opaco e HttpOnly para manter consistentes as recomendações durante lançamentos faseados; não é utilizado para publicidade nem rastreamento entre sites. A aplicação no navegador também utiliza armazenamento local, armazenamento de sessão e IndexedDB para preferências, referências a ficheiros recentes, estado da área de trabalho e dados de documentos que decida conservar. O EVB Viewer não define cookies publicitários nem de terceiros. Pode remover cookies e dados guardados pelo navegador através dos controlos de dados de sites do navegador; ao fazê-lo, repõe as preferências e os dados locais da aplicação.',
        },
        retention: {
            heading: 'Conservação e opções',
            body: 'Os dados locais da aplicação permanecem no seu dispositivo até os remover ou desinstalar a aplicação. Controla quais os documentos e anexos que são abertos ou enviados para serviços opcionais do assistente. As estatísticas de utilização são mantidas no nosso servidor durante até 25 meses e depois eliminadas.',
        },
        contact: {
            heading: 'Contacto',
            body: 'Neste momento, não está disponível um contacto privado para pedidos de privacidade. Não publique dados pessoais nem Error IDs em canais públicos.',
        },
    },
    'pt-BR': {
        seo: {
            title: 'Política de privacidade',
            description:
                'Política de privacidade do aplicativo desktop, do aplicativo web, do site e dos recursos opcionais do assistente do EVB Viewer.',
        },
        hero: {
            title: 'Política de privacidade',
            subtitle: 'Como o EVB Viewer trata documentos, configurações, dados analíticos e recursos opcionais do assistente.',
            effectiveDate: 'Em vigor desde 13 de dezembro de 2026',
        },
        documents: {
            heading: 'Documentos e processamento local',
            body: 'O EVB Viewer abre os documentos que você selecionar. No aplicativo desktop, a visualização, o OCR, as anotações, as operações de página e a exportação são realizados no seu dispositivo. O aplicativo web processa os documentos selecionados no navegador, a menos que você escolha um recurso que use explicitamente um serviço externo. Por padrão, o EVB Viewer não envia seus documentos ao desenvolvedor.',
        },
        assistant: {
            heading: 'Serviços opcionais do assistente',
            body: 'Os recursos do assistente são opcionais. Quando você usa um assistente baseado no Codex, OpenAI ou Anthropic Claude, as solicitações e qualquer conteúdo ou anexo que você decidir incluir são enviados a esse provedor por meio da sua conta e seguem os termos e a política de privacidade dele. O EVB Viewer não vende essas informações.',
        },
        diagnostics: {
            heading: 'Relatórios de erros opcionais do Sentry',
            body: 'O EVB Viewer é o controlador e usa a Functional Software, Inc. d/b/a Sentry como operadora para relatórios opcionais de erros do cliente. Os relatórios do aplicativo desktop e do navegador só são enviados com o seu consentimento. Um relatório pode conter um Error ID aleatório, data e hora, gravidade, código de diagnóstico, versão do aplicativo, nome e versão do sistema operacional e do ambiente de execução, quadros da pilha do EVB Viewer (arquivo, função, linha e coluna) e o tipo e a mensagem do erro depois que caminhos locais, nomes de arquivos, URLs e texto entre aspas são removidos. Em uma falha nativa, registra qual processo terminou e por quê; o despejo de memória nunca é enviado. Nunca contém documentos ou texto, caminhos ou registros locais, URLs ou dados da solicitação, saída do console, capturas de tela, anexos, dados da conta, endereço IP nem identidade. É usado somente para diagnosticar falhas e erros do produto, nunca para análise, publicidade, criação de perfil, IA ou treinamento. O Sentry mantém os eventos por até 90 dias na região da UE e pode usar seus suboperadores publicados e o DPA e as Cláusulas Contratuais Padrão para transferências posteriores limitadas. Você pode retirar o consentimento a qualquer momento. O serviço web do EVB Viewer não envia relatórios de erros do servidor.',
        },
        analytics: {
            heading: 'Dados analíticos e informações técnicas',
            body: 'O site do EVB Viewer, o aplicativo web e seu espelho enviam estatísticas de uso para o Umami, que roda em nosso próprio servidor hospedado na OVHcloud. Nenhum serviço de análise de terceiros é usado. Eles registram caminhos de páginas sem parâmetros de consulta, o endereço do site de origem, país e região, navegador, sistema operacional e tipo de dispositivo, além de alguns eventos de recursos: o tipo de documento aberto e como foi aberto, o download de um instalador (plataforma, arquitetura, versão) e o uso da dica de instalação. Os visitantes são contados com um hash do endereço IP e do navegador que é renovado mensalmente. O endereço IP em si não é armazenado, nenhum cookie é definido e nomes, caminhos e conteúdos de documentos nunca são incluídos. O aplicativo para desktop envia uma contagem anônima por dia: versão do aplicativo, sistema operacional, arquitetura, distribuição e se é a primeira contagem da semana ou do mês. Ela não contém nenhum identificador e pode ser desativada em Configurações. A extensão para o Chrome não envia dados analíticos.',
        },
        extension: {
            heading: 'Extensão para o Chrome',
            body: 'A extensão do EVB Viewer para o Chrome abre documentos PDF e DjVu no próprio visualizador em vez do visualizador do Chrome. Quando você abre um desses documentos, a extensão o baixa do site que o fornece, com os cookies do seu navegador para esse site, como o Chrome faria. O Chrome informa à extensão o endereço de cada página que uma guia abre; a extensão o usa apenas para reconhecer documentos PDF e DjVu, solicita cada documento apenas ao site do link, seguindo os redirecionamentos como o Chrome faria, e nunca armazena os endereços das páginas nem os compartilha com ninguém. Os documentos são processados e mantidos no armazenamento da extensão no seu navegador, e Salvar em Downloads grava uma cópia na sua pasta de downloads. Os modelos de idioma de OCR são baixados do GitHub na primeira vez que você usa um idioma. A extensão não envia dados de análise; os relatórios de erros seguem a seção do Sentry acima e só são enviados com o seu consentimento. Remover a extensão apaga os documentos e as configurações armazenados.',
        },
        settings: {
            heading: 'Configurações, arquivos recentes e atualizações',
            body: 'As preferências do aplicativo, o estado da área de trabalho e as referências a arquivos recentes podem ser armazenados localmente no seu dispositivo. O aplicativo desktop pode acessar o GitHub para procurar e baixar atualizações. O sistema operacional e os serviços da loja de aplicativos podem processar outras informações técnicas conforme suas próprias políticas.',
        },
        storage: {
            heading: 'Cookies e armazenamento do navegador',
            body: 'O EVB Viewer usa cookies próprios para lembrar o idioma e o tema tanto no site de downloads quanto no aplicativo web, a plataforma e a arquitetura detectadas no site de downloads e, no aplicativo web, a escala da interface, a disponibilidade das ferramentas do navegador, o fechamento do aviso de instalação e uma lista compacta de referências a arquivos recentes para que as páginas sejam renderizadas sem saltos de layout. Os cookies de idioma podem durar até um ano e os cookies de preferências e estado até 180 dias. O site de downloads também usa por até 90 dias um cookie de coorte opaco e HttpOnly para manter consistentes as recomendações durante lançamentos graduais; ele não é usado para publicidade nem rastreamento entre sites. O aplicativo web também usa armazenamento local, armazenamento de sessão e IndexedDB para preferências, referências a arquivos recentes, estado do espaço de trabalho e dados de documentos que você decidir manter. O EVB Viewer não define cookies de publicidade nem de terceiros. Você pode remover cookies e dados armazenados pelo navegador usando os controles de dados de sites do navegador; isso redefine as preferências e os dados locais do aplicativo.',
        },
        retention: {
            heading: 'Retenção e escolhas',
            body: 'Os dados locais do aplicativo permanecem no seu dispositivo até que você os remova ou desinstale o aplicativo. Você controla quais documentos e anexos são abertos ou enviados aos serviços opcionais do assistente. As estatísticas de uso são mantidas em nosso servidor por até 25 meses e depois excluídas.',
        },
        contact: {
            heading: 'Contato',
            body: 'No momento, não há um contato privado disponível para solicitações de privacidade. Não publique dados pessoais nem Error IDs em canais públicos.',
        },
    },
    ru: {
        seo: {
            title: 'Политика конфиденциальности',
            description:
                'Политика конфиденциальности десктопного приложения, браузерной версии, сайта и опциональных функций ассистента EVB Viewer.',
        },
        hero: {
            title: 'Политика конфиденциальности',
            subtitle: 'Как EVB Viewer обрабатывает документы, настройки, аналитику и данные опциональных функций ассистента.',
            effectiveDate: 'Действует с 13 декабря 2026 года',
        },
        documents: {
            heading: 'Документы и локальная обработка',
            body: 'EVB Viewer открывает выбранные вами документы. В десктопном приложении просмотр документов, OCR, аннотирование, операции со страницами и экспорт выполняются на вашем устройстве. Браузерная версия обрабатывает выбранные документы в браузере, если только вы не выберете функцию, которая явно использует внешний сервис. По умолчанию EVB Viewer не загружает ваши документы разработчику.',
        },
        assistant: {
            heading: 'Опциональные сервисы ассистента',
            body: 'Функции ассистента необязательны. При использовании ассистента на базе Codex, OpenAI или Anthropic Claude запросы, а также выбранные вами материалы и вложения отправляются соответствующему провайдеру через вашу учётную запись и регулируются его условиями и политикой конфиденциальности. EVB Viewer не продаёт эту информацию.',
        },
        diagnostics: {
            heading: 'Необязательные отчёты об ошибках через Sentry',
            body: 'EVB Viewer является контролёром и использует Functional Software, Inc. d/b/a Sentry как обработчика необязательных клиентских отчётов об ошибках. Десктопное приложение и браузер отправляют отчёты только с вашего согласия. Отчёт может содержать случайный Error ID, время, уровень серьёзности, код диагностики, версию приложения, название и версию операционной системы и среды выполнения, кадры стека EVB Viewer (файл, функция, строка и столбец), а также тип и сообщение ошибки после удаления локальных путей, имён файлов, URL и текста в кавычках. При нативном сбое фиксируется, какой процесс завершился и почему; дамп памяти никогда не отправляется. В нём никогда нет документов или текста, локальных путей или журналов, URL или данных запроса, вывода консоли, снимков экрана, вложений, данных учётной записи, IP-адреса или личности. Отчёты используются только для диагностики сбоев и ошибок продукта, а не для аналитики, рекламы, профилирования, ИИ или обучения. Sentry хранит события до 90 дней в регионе ЕС и может использовать опубликованных субобработчиков, DPA и Стандартные договорные положения для ограниченной дальнейшей передачи. Вы можете в любой момент отозвать согласие и остановить будущие отчёты. Веб-сервис EVB Viewer не отправляет серверные отчёты об ошибках.',
        },
        analytics: {
            heading: 'Аналитика и техническая информация',
            body: 'Сайт EVB Viewer, браузерная версия и её зеркало отправляют статистику использования в Umami, развёрнутый на нашем собственном сервере в OVHcloud. Сторонние сервисы аналитики не используются. Учитываются пути страниц без параметров запроса, адрес сайта-источника, страна и регион, браузер, операционная система и тип устройства, а также несколько событий функций: тип открытого документа и способ открытия, скачивание установщика (платформа, архитектура, версия) и взаимодействие с подсказкой об установке. Посетители учитываются по хешу IP-адреса и браузера, который обновляется ежемесячно. Сам IP-адрес не сохраняется, файлы cookie не устанавливаются, а имена, пути и содержимое документов никогда не передаются. Настольное приложение отправляет один анонимный счётчик в день: версию приложения, операционную систему, архитектуру, канал распространения и признак первого запуска за неделю или месяц. В нём нет идентификаторов, и его можно отключить в настройках. Расширение для Chrome не отправляет аналитику.',
        },
        extension: {
            heading: 'Расширение для Chrome',
            body: 'Расширение EVB Viewer для Chrome открывает документы PDF и DjVu в собственном просмотрщике вместо встроенного в Chrome. Когда вы открываете такой документ, расширение загружает его с сайта, который его отдаёт, с cookie вашего браузера для этого сайта — так же, как это сделал бы сам Chrome. Chrome сообщает расширению адрес каждой страницы, открываемой во вкладке; расширение использует его только для того, чтобы распознать документы PDF и DjVu, запрашивает документ только у сайта, на который ведёт ссылка, проходя его перенаправления так же, как Chrome, и никогда не сохраняет адреса страниц и ни с кем ими не делится. Документы обрабатываются и хранятся в хранилище расширения в вашем браузере, а «Сохранить в „Загрузки“» записывает копию в папку загрузок. Языковые модели OCR загружаются с GitHub при первом использовании языка. Расширение не отправляет аналитику; отчёты об ошибках подчиняются разделу о Sentry выше и отправляются только с вашего согласия. При удалении расширения его сохранённые документы и настройки удаляются.',
        },
        settings: {
            heading: 'Настройки, недавние файлы и обновления',
            body: 'Настройки приложения, состояние рабочего пространства и ссылки на недавние файлы могут храниться локально на вашем устройстве. Десктопное приложение может обращаться к GitHub для проверки и загрузки обновлений. Службы операционной системы и магазина приложений могут обрабатывать дополнительную техническую информацию согласно собственным политикам.',
        },
        storage: {
            heading: 'Файлы cookie и хранилища браузера',
            body: 'EVB Viewer использует собственные файлы cookie, чтобы запоминать язык и тему как на сайте загрузки, так и в браузерной версии, определённые на сайте загрузки платформу и архитектуру, а в браузерной версии — масштаб интерфейса, доступность браузерных инструментов, скрытие подсказки об установке и компактный список ссылок на недавние файлы для отрисовки страниц без скачков вёрстки. Файлы cookie языка могут храниться до одного года, а файлы cookie настроек и состояния — до 180 дней. Сайт загрузки также использует непрозрачный файл cookie когорты с атрибутом HttpOnly сроком до 90 дней, чтобы рекомендации по поэтапно выпускаемым версиям оставались согласованными; он не используется для рекламы или межсайтового отслеживания. Браузерная версия также использует локальное и сеансовое хранилища и IndexedDB для настроек, ссылок на недавние файлы, состояния рабочего пространства и данных документов, которые вы решили сохранить. EVB Viewer не устанавливает рекламные или сторонние файлы cookie. Удалить файлы cookie и данные браузера можно в настройках данных сайтов вашего браузера; при этом настройки и локально сохранённые данные приложения будут сброшены.',
        },
        retention: {
            heading: 'Хранение данных и ваш выбор',
            body: 'Локальные данные приложения остаются на устройстве, пока вы их не удалите или не удалите приложение. Вы сами выбираете, какие документы и вложения открывать или отправлять опциональным сервисам ассистента. Статистика использования хранится на нашем сервере до 25 месяцев, после чего удаляется.',
        },
        contact: {
            heading: 'Связаться с нами',
            body: 'В настоящее время закрытый канал для запросов о конфиденциальности недоступен. Не публикуйте персональные данные или Error ID в открытых каналах.',
        },
    },
} satisfies Record<TLocale, IPrivacyMessages>;
