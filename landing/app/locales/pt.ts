export default {
    app: {
        title: 'EVB Viewer',
        description:
            'Ferramentas offline para limpar digitalizações brutas e ficheiros DjVu, fazer OCR, adicionar anotações e exportar PDFs no navegador e no macOS, Windows, Linux e Android. Gratuito e com licença MIT.',
    },
    header: {
        nav: {
            home: 'Início',
            features: 'Funcionalidades',
            docs: 'Documentação',
        },
        github: 'GitHub',
    },
    colorMode: {
        switchToDark: 'Mudar para modo escuro',
        switchToLight: 'Mudar para modo claro',
    },
    footer: {
        copyright: 'Copyright © 2026 {author}',
        author: 'Eugene Barsky',
        docs: 'Documentação',
        features: 'Funcionalidades',
        viewSource: 'Ver código-fonte',
        privacy: 'Privacidade',
        license: 'Licença MIT',
        linksLabel: 'Ligações do site',
        sentryAcknowledgement: {
            message: 'Agradecemos à Sentry o apoio ao EVB Viewer através do seu programa de código aberto.',
            linkLabel: 'Saiba mais sobre a Sentry para código aberto',
        },
    },
    tutorials: {
        computer: 'Computador',
        phone: 'Navegador no telemóvel',
        android: 'Aplicação para Android',
        mac: 'Aplicação para Mac',
        browser: 'Navegador',
        written: 'Guia escrito',
        silent: 'Vídeo sem som',
        english: 'O vídeo mostra a interface em inglês.',
        progress: 'Passo {current} de {count}',
        steps: 'Instruções',
        enlarged: 'Pormenor ampliado',
        previous: 'Passo anterior',
        next: 'Passo seguinte',
        replay: 'Repetir passo',
        speed: 'Velocidade',
        expand: 'Ampliar o guia',
        collapse: 'Reduzir o guia',
        unavailable: 'Ainda não há guia para esta interface. Escolha outra opção.',
        failed: 'Vídeo indisponível. Siga os passos abaixo.',
        related: 'Guia relacionado',
        layout: 'Interface',
        original: 'No vídeo',
        wide: 'Numa barra de ferramentas larga, clique na tesoura.',
        title: 'Tutoriais',
        overview: 'Vídeos curtos e instruções passo a passo para o EVB Viewer.',
        copy: 'Copiar ligação',
        copied: 'Ligação copiada',
        manualCopy: 'Copie esta ligação manualmente:',
        search: 'Procurar um tutorial',
        empty: 'Sem resultados. Experimente outra palavra.',
        reset: 'Mostrar todos os tutoriais',
        pages: 'Organizar páginas',
        reading: 'Leitura e navegação',
        scans: 'Limpar digitalizações e reconhecer texto',
        share: 'Anotar e partilhar',
        files: 'Converter e reparar ficheiros',
        extractPages: {
            title: 'Selecionar e extrair páginas de um PDF',
        },
    },
    home: {
        seo: {
            title: 'Aplicação web EVB Viewer e transferências desktop',
            description:
                'Use o EVB Viewer na Web ou transfira-o para Android, macOS, Windows ou Linux. Abra digitalizações, execute o OCR e guarde PDF pesquisáveis.',
            ogTitle: 'EVB Viewer para trabalho com documentos na web e no desktop',
        },
        hero: {
            lede: 'O EVB Viewer limpa digitalizações brutas e ficheiros DjVu, reconhece o seu texto e guarda PDFs pesquisáveis e anotáveis. Funciona offline no macOS, Windows e Linux, é gratuito e tem licença MIT.',
            title: 'Transforme digitalizações brutas em PDFs pesquisáveis',
            iosWebApp: 'No iPhone ou iPad, use a aplicação Web.',
            legacyWindowsWebApp: 'No Windows 7, 8 ou 8.1, use a aplicação Web no Firefox 115 ESR.',
            downloadFor: 'Transferir para {platform}',
            downloadInstaller: 'Transferir {installerLabel}',
            browseInstallers: 'Ver todos os instaladores',
            chromeExtension: 'Extensão Chrome',
            openInBrowser: 'Usar no navegador',
        },
        film: {
            ariaLabel: 'Após o reconhecimento do texto alemão do livro de 1880, o EVB Viewer encontra duas ocorrências de «Edessa».',
            play: 'Reproduzir a gravação',
            pause: 'Pausar a gravação',
            position: 'Posição na gravação',
            caption: 'Limpamos as páginas digitalizadas de um livro de 1880, reconhecemos o texto em alemão e procuramos «Edessa».',
        },
        installers: {
            loading: 'A carregar links da versão mais recente...',
            error: 'Não foi possível carregar os artefactos da versão neste momento.',
            retry: 'Tentar novamente',
            stableRelease: 'Versão estável no GitHub',
            nightly: {
                title: 'Transferências Nightly',
                hint: 'As versões de teste podem conter erros. Para uso diário, escolha a versão normal acima.',
                androidHint: 'No Android, só é possível voltar a instalar a versão estável quando houver uma versão estável mais recente.',
                all: 'Todas as transferências e notas da versão Nightly no GitHub',
            },
            noArtifacts: 'Não foram encontrados artefactos de instalador na versão mais recente.',
            recommended: 'Recomendado',
            mirror: 'Espelho',
            store: {
                title: 'Microsoft Store',
                detail: 'Aplicação Windows assinada pela Microsoft',
                meta: 'Atualizações automáticas através da Store',
                ariaLabel: 'Obter o EVB Viewer na Microsoft Store',
            },
            chromeStore: {
                title: 'Chrome Web Store',
                detail: 'Visualizador de PDF e DjVu para o Chrome',
                meta: 'Atualizações automáticas através da Web Store',
                ariaLabel: 'Obter o EVB Viewer na Chrome Web Store',
            },
            packageSize: '{package} · {size}',
            android: {
                verify: 'Instalar e verificar o APK',
                certificate: 'Certificado de assinatura (SHA-256)',
                copy: 'Copiar',
                copied: 'Copiado',
            },
            platformHint: {
                android: 'Para telemóveis e tablets ARM64 com Android 10 ou posterior.',
                macos: 'Para Macs com Apple Silicon (chips da série M) e macOS 14 ou posterior.',
                windows:
                    'Para Windows 10 (versão 1803 ou posterior) e Windows 11. A maioria dos PCs Windows usa Intel/AMD 64-bit; escolha ARM64 para dispositivos Snapdragon ou ARM.',
                linux: 'Pacotes DEB para Ubuntu 22.04, Debian 12 ou posteriores e distribuições derivadas.',
                chrome: 'Substitui o visualizador de PDF do Chrome e abre ligações DjVu diretamente no Chrome 128+ e navegadores Chromium.',
                default: 'Escolha a build que corresponde ao seu sistema operativo e processador.',
            },
            arch: {
                appleSilicon: 'Apple Silicon',
                x64: 'Intel / AMD 64-bit',
                arm64: 'ARM64',
                universal: 'Universal',
            },
            package: {
                deb: 'Pacote DEB',
                dmg: 'Instalador DMG',
                exe: 'Instalador EXE',
            },
            detail: {
                androidArm64: 'Android 10 ou posterior · ARM64',
                linuxDeb: 'Pacote Ubuntu/Debian',
                macosArm64: 'Para Macs com chips da série M',
                windowsArm64: 'Para PCs Snapdragon e ARM',
                windowsX64: 'Para a maioria dos PCs Intel/AMD',
            },
        },
        features: {
            title: 'O que faz',
            items: {
                cleanup: {
                    title: 'Limpeza de digitalizações',
                    text: 'Endireita, remove manchas, binariza, recorta e separa páginas duplas com um motor nativo, com comparação antes e depois de cada página.',
                },
                ocr: {
                    title: 'Reconhecimento de texto em mais de 30 idiomas',
                    text: 'O reconhecimento ótico de carateres (OCR) permite pesquisar e copiar texto de páginas digitalizadas.',
                },
                search: {
                    title: 'Pesquisa e navegação',
                    text: 'Pesquise o texto reconhecido em todas as páginas, salte entre correspondências e navegue com miniaturas, marcadores, separadores e vistas divididas.',
                },
                annotate: {
                    title: 'Anotações no ficheiro',
                    text: 'Realce, sublinhe, risque, desenhe e acrescente notas. As anotações são guardadas no próprio PDF.',
                },
                pages: {
                    title: 'Trabalho com páginas',
                    text: 'Elimine, extraia, reordene, rode e recorte páginas, ou combine PDFs, ficheiros DjVu e imagens num único PDF.',
                },
                export: {
                    title: 'Exportação',
                    text: 'Guarde o documento em PDF, as páginas em PNG, JPG ou TIFF e o texto em DOCX.',
                },
            },
        },
        audience: {
            title: 'Para quem',
            items: {
                archives: {
                    title: 'Arquivos e bibliotecas',
                    text: 'Transforme lotes de digitalizações brutas em PDFs limpos e pesquisáveis, prontos a catalogar e partilhar.',
                },
                scholars: {
                    title: 'Historiadores e filólogos',
                    text: 'Pesquise edições antigas na língua original e mantenha as suas notas na página.',
                },
                students: {
                    title: 'Estudantes e investigadores',
                    text: 'Reúna fontes, realce passagens e exporte as páginas que cita.',
                },
                personal: {
                    title: 'Bibliotecas pessoais de digitalizações',
                    text: 'Limpe livros digitalizados e ficheiros DjVu em casa, offline, sem carregar nada.',
                },
            },
        },
        faq: {
            title: 'Perguntas',
            items: {
                free: {
                    question: 'É gratuito?',
                    answer: 'Sim. O EVB Viewer é gratuito e de código aberto com licença MIT, sem anúncios, contas nem subscrições.',
                },
                files: {
                    question: 'Os meus documentos são enviados para algum lado?',
                    answer: 'O EVB Viewer processa os ficheiros no seu dispositivo. Se utilizar o assistente de IA, este poderá enviar conteúdo do documento ao fornecedor que escolher.',
                },
                languages: {
                    question: 'Que idiomas o OCR reconhece?',
                    answer: 'Mais de 30, incluindo português, inglês, alemão, francês, russo, grego, hebraico, árabe e siríaco. Cada modelo de idioma é transferido uma única vez, na primeira utilização, e depois funciona offline.',
                },
                formats: {
                    question: 'Que ficheiros abre?',
                    answer: 'PDF, DjVu, PNG, JPEG, TIFF, BMP, WebP e GIF. Pode combinar vários num único PDF.',
                },
                browser: {
                    question: 'Posso usá-lo sem instalar nada?',
                    answer: 'Sim, em {webAppUrl}. A aplicação web abre PDFs, ficheiros DjVu e imagens locais, faz OCR nos mesmos idiomas da aplicação para computador e edita, guarda, combina e otimiza documentos grandes. A limpeza da digitalização abre um novo PDF sem alterar o ficheiro original.',
                },
                chromeExtension: {
                    question: 'Existe uma extensão para o Chrome?',
                    answer: 'Sim, na Chrome Web Store. Substitui o visualizador de PDF integrado do Chrome e abre ligações PDF e DjVu diretamente no EVB Viewer com pesquisa, anotações, edição de páginas, OCR e limpeza de digitalizações, mantendo tudo localmente no navegador. Ative «Permitir acesso a URLs de ficheiro» nas definições da extensão do Chrome para abrir também ficheiros locais.',
                },
                assistant: {
                    question: 'Usa IA?',
                    answer: 'O EVB Assistant é opcional e vem desativado por predefinição. Se o ativar, usa a sua própria conta Codex, Claude ou Pi e pode expor um servidor MCP local; a limpeza das digitalizações, o OCR, a pesquisa e a exportação nunca o usam.',
                },
            },
        },
        entryPoints: {
            heading: 'Que versão escolher?',
            description:
                'Comece na aplicação web para ficheiros locais rápidos, adicione a extensão para o Chrome para abrir ligações PDF e DjVu diretamente no Chrome ou instale a aplicação desktop para integração nativa com o sistema operativo e tarefas mais pesadas.',
            web: {
                title: 'Aplicação web',
                description:
                    'Ideal para abrir PDFs, ficheiros DjVu e imagens comuns imediatamente, depois rever, marcar e exportar sem instalar nada.',
                point1: 'Abertura de ficheiros PDF, DjVu e imagens',
                point2: 'Sem instalação nem atualizações manuais',
                point3: 'Limpeza de digitalizações, reconhecimento de texto e edição de páginas',
            },
            chromeExtension: {
                title: 'Extensão para o Chrome',
                description: 'Ideal quando abre ligações PDF e DjVu no Chrome e quer que o EVB Viewer substitua o visualizador integrado.',
                point1: 'Substitui o visualizador de PDF do Chrome e abre ligações DjVu',
                point2: 'Executa localmente pesquisa, anotações, edição de páginas, OCR e limpeza de digitalizações',
                point3: 'Acesso opcional a ficheiros locais e modo anónimo nas definições do Chrome',
            },
            desktop: {
                title: 'Aplicação desktop',
                description:
                    'Utilize a aplicação para computador para trabalhar com ficheiros grandes ou juntar muitos documentos num único PDF.',
                point1: 'Limpeza de digitalizações antes do OCR',
                point2: 'Trabalhos maiores de junção e exportação',
                point3: 'Diálogos desktop nativos e integração com o sistema operativo',
            },
        },
        explore: {
            heading: 'Explore o produto em contexto',
            description:
                'Use as páginas detalhadas para orientação sobre funcionalidades do navegador vs. desktop e um guia prático do utilizador.',
        },
    },
    features: {
        seo: {
            title: 'Funcionalidades do EVB Viewer para navegador e desktop',
            ogTitle: 'Visão geral das funcionalidades do EVB Viewer',
            ogDescription:
                'Limpe as digitalizações, reconheça o texto e edite ficheiros PDF. Compare as funções do navegador e da aplicação para computador.',
        },
        hero: {
            badge: 'Limpeza nativa de digitalizações e OCR',
            title: 'Limpe digitalizações brutas, depois pesquise e anote o PDF',
            subtitle:
                'Endireite as páginas, remova manchas e separe as páginas duplas. O reconhecimento de texto está disponível em mais de 30 idiomas, tanto no navegador como na aplicação para computador.',
        },
        capabilities: {
            heading: 'Capacidades principais do espaço de trabalho',
            description:
                'Leia, reveja, anote, reorganize e exporte documentos num só espaço de trabalho, depois escolha o ambiente que se adequa à tarefa.',
        },
        cards: {
            pdfDjvu: {
                title: 'PDF, imagens e DjVu onde fizer sentido',
                description:
                    'Fluxos de trabalho no navegador abrem PDFs locais, ficheiros DjVu e imagens comuns. A aplicação desktop evita limites de memória do navegador em trabalhos mais pesados.',
            },
            ocr: {
                title: 'Pesquisar num documento digitalizado',
                description:
                    'O texto é reconhecido no seu dispositivo. Guarde o PDF para poder pesquisar palavras quando voltar a abri-lo.',
            },
            annotations: {
                title: 'Ferramentas de anotação avançadas',
                description: 'Realce, sublinhe, risque, desenhe, coloque notas e mantenha o trabalho de revisão dentro do ficheiro.',
            },
            pages: {
                title: 'Operações de página',
                description:
                    'Elimine, extraia, reordene, rode, recorte e capture páginas. Junções no navegador têm limite de memória; desktop é melhor para lotes grandes.',
            },
            workspace: {
                title: 'Gestão do espaço de trabalho',
                description:
                    'Use separadores, layouts divididos, marcadores, pesquisa e painéis laterais focados em vez de alternar entre ferramentas.',
            },
            exports: {
                title: 'Múltiplos destinos de exportação',
                description:
                    'Exporte para PDF, PNG, JPG, TIFF e DOCX a partir do mesmo espaço de trabalho que tratou da revisão e das edições.',
            },
        },
        workflow: {
            heading: 'Como o produto se encaixa no trabalho real',
            description:
                'Uma sessão típica do EVB Viewer começa com trabalho rápido no navegador e passa para desktop para tarefas maiores.',
            load: {
                title: 'Comece no navegador',
                body: 'Abra imediatamente um PDF local, ficheiro DjVu ou imagem quando uma instalação atrasaria a tarefa.',
            },
            review: {
                title: 'Reveja e anote',
                body: 'Pesquise, comente, realce, compare e reorganize páginas sem sair do espaço de trabalho.',
            },
            edit: {
                title: 'Use a aplicação desktop para tarefas maiores',
                body: 'Instale a aplicação desktop para integração nativa com o sistema operativo e trabalhos maiores de junção/exportação.',
            },
            export: {
                title: 'Exporte o resultado',
                body: 'Guarde o resultado no formato de que o fluxo de trabalho precisa em vez de reconstruir o documento noutro sítio.',
            },
        },
        platforms: {
            heading: 'Requisitos do sistema',
            description: 'Veja qual a versão compatível com o seu dispositivo e como instalá-la.',
            colOs: 'Plataforma',
            colArch: 'Requisitos',
            colInstallers: 'Instalação',
            web: 'Aplicação web',
            webArch: 'Chrome ou Edge 128+, Firefox 115+, Safari 17.4+',
            webInstallers: 'Sem instalação',
            unsupportedNote:
                'A aplicação de secretária não funciona no Windows 7, 8 ou 8.1 nem nos Mac com Intel. No Windows 7, 8 e 8.1, use a aplicação Web no Firefox 115 ESR. Em navegadores sem acesso ao sistema de ficheiros, como o Firefox e o Safari, guardar transfere uma cópia.',
            chrome: 'Chrome',
            chromeExtension: 'Extensão para o Chrome',
            chromeArch: 'Chrome 128+ e navegadores Chromium',
            chromeInstallers: 'Chrome Web Store',
            macOs: 'macOS',
            macArch: 'macOS 14 ou posterior, Apple Silicon',
            macInstallers: 'DMG assinado, atualizações na aplicação',
            windows: 'Windows',
            winArch: 'Windows 10 (versão 1803 ou posterior) ou Windows 11, x64 ou ARM64',
            winInstallers: 'Instalador NSIS EXE, atualizações na aplicação',
            linux: 'Linux',
            linuxArch: 'glibc 2.35 ou posterior (Ubuntu 22.04, Debian 12 ou posteriores), x64 ou ARM64',
            android: 'Android',
            androidArch: 'Android 10 ou posterior, ARM64',
            androidInstallers: 'APK assinado, atualizações na aplicação',
            linuxInstallers: 'DEB, atualizações na aplicação em instalações suportadas',
        },
    },
    docs: {
        seo: {
            title: 'Documentação do EVB Viewer para fluxos no navegador e no desktop',
            ogTitle: 'Guia do utilizador do EVB Viewer',
            ogDescription:
                'Saiba como abrir ficheiros, limpar páginas digitalizadas e reconhecer o texto no navegador ou na aplicação para computador.',
        },
        hero: {
            title: 'Guias para a aplicação no navegador e a aplicação desktop',
            subtitle:
                'Comece com a aplicação web para trabalho rápido com PDF, DjVu e imagens locais, incluindo OCR, depois passe para a aplicação desktop para integração nativa com o sistema operativo ou trabalhos maiores de junção/exportação.',
        },
        guideCardAction: 'Ir para a secção',
        browserQuickstart: {
            heading: 'Início rápido no navegador',
            intro: 'Use a aplicação web quando o trabalho começa com um PDF local, ficheiro DjVu ou imagem comum e quer avançar imediatamente.',
            li1: 'Abra um PDF, ficheiro DjVu ou imagem suportada diretamente no espaço de trabalho do navegador.',
            li2: 'Use pesquisa, notas, realces, reordenação de páginas, recorte, OCR e exportação sem instalar a aplicação desktop. Deixe lotes de junção muito grandes para o desktop.',
            li3: 'Fluxos de trabalho no navegador são melhores para ficheiros leves, ciclos rápidos de revisão e lotes de junção limitados.',
            li4: 'O OCR no navegador lê os mesmos idiomas da aplicação desktop. Pode limpar as digitalizações no navegador antes de executar o OCR.',
        },
        chromeExtension: {
            heading: 'Extensão para o Chrome',
            intro: 'Instale o EVB Viewer a partir da Chrome Web Store para substituir o visualizador de PDF integrado do Chrome e abrir ligações PDF e DjVu diretamente no espaço de trabalho do EVB Viewer.',
            li1: 'Abre ligações web para ficheiros PDF e DjVu no EVB Viewer mantendo o endereço do documento na barra de URL do Chrome.',
            li2: 'Executa localmente pesquisa, anotações, edição de páginas, OCR, limpeza de digitalizações e conversão de DjVu para PDF no armazenamento da extensão.',
            li3: 'Use «Abrir no Chrome» enquanto o ficheiro carrega para devolver o separador ao Chrome, ou guarde uma cópia na pasta de Transferências a partir da barra de estado.',
            li4: 'Para abrir ficheiros locais do disco, aceda a {extensionsUrl}, abra os detalhes do EVB Viewer e ative {allowFileUrls}. Ative {allowIncognito} para a usar em janelas anónimas.',
            allowFileUrlsLabel: 'Permitir acesso a URLs de ficheiro',
            allowIncognitoLabel: 'Permitir na Navegação anónima',
            action: 'Instalar na Chrome Web Store',
        },
        bookmarks: {
            title: 'Nesta página',
            browserQuickstart: 'Início rápido no navegador',
            chromeExtension: 'Extensão para o Chrome',
            repository: 'Repositório',
            workspaceOverview: 'Visão geral do espaço de trabalho',
            unsignedInstallation: 'Instalação',
            openAndCombine: 'Abrir e combinar ficheiros',
            tabsAndSplits: 'Separadores e editor dividido',
            windowManagement: 'Gestão de janelas',
            pagesPanel: 'Painel de páginas e ordenação',
            annotationsNotes: 'Anotações e notas',
            bookmarksPanel: 'Painel de marcadores',
            searchNavigation: 'Pesquisa e navegação',
            ocrExport: 'OCR e exportações',
            menusShortcuts: 'Menus e atalhos',
            accessibility: 'Leitores de ecrã e acesso por teclado',
            license: 'Licença',
        },
        workspace: {
            heading: 'Visão geral do espaço de trabalho',
            intro: 'Tanto no navegador como na aplicação para computador pode abrir ficheiros PDF e DjVu e imagens, limpar as páginas digitalizadas e reconhecer o texto.',
            li1: 'Topo: barra de separadores para abrir, reordenar, dividir e mover separadores.',
            li2: 'Abaixo dos separadores: barra de ferramentas para guardar, imprimir, anular/refazer, zoom, modo seleção/mão, anotações, Digitalização e OCR, Procurar, Mais ferramentas e Definições.',
            li3: 'Centro: visualizador de documentos com layouts de página única ou páginas lado a lado.',
            li4: 'Barra lateral esquerda: painéis de anotações, páginas, marcadores e pesquisa.',
            li5: 'Barra de estado inferior: caminho do ficheiro, tamanho do ficheiro, zoom, estado de gravação e «Mostrar na pasta».',
        },
        unsigned: {
            heading: 'Instalar builds desktop',
            intro: 'Transfira a versão para o seu computador a partir do site do EVB Viewer ou da página oficial de versões no GitHub.',
            li1: 'Instale sempre ficheiros publicados nos lançamentos de {repo}.',
            li2: 'O Windows SmartScreen pode mostrar um aviso para o instalador EXE autónomo; siga os passos para Windows abaixo se aparecer.',
            macosHeading: 'macOS (DMG):',
            macosLi1: 'Abra o DMG e arraste o EVB Viewer para Aplicações.',
            macosLi2:
                'As compilações para macOS são assinadas com Developer ID e autenticadas pela Apple. Inicie o EVB Viewer a partir de Aplicações. Se não conseguir atualizar essa cópia, peça a um administrador ou instale uma cópia na pasta Aplicações dentro da sua pasta pessoal.',
            windowsHeading: 'Windows (EXE):',
            windowsLi1: 'Execute o instalador EXE a partir de Transferências.',
            windowsLi2: 'Se aparecer o SmartScreen, clique em {moreInfo} e depois em {runAnyway}.',
            windowsLi3:
                'Conclua a instalação e inicie o EVB Viewer a partir do menu Iniciar ou do atalho no ambiente de trabalho. As futuras atualizações instalam-se na aplicação.',
            androidHeading: 'Instalação no Android',
            androidSource:
                'Transfira o APK assinado da página de transferências do EVB Viewer. A aplicação não é distribuída pelo Google Play.',
            androidVerify:
                'Use o AppVerifier ou execute {command} e compare a impressão digital SHA-256 do certificado de assinatura com a da página de transferências.',
            androidInstall:
                'Permita que o navegador instale aplicações desconhecidas, abra o APK e toque em Instalar. Depois pode revogar a permissão.',
            androidUpdates: 'Receberá as próximas atualizações na aplicação.',
            androidOcr: 'Os modelos de OCR são transferidos na primeira utilização de cada idioma.',
            linuxHeading: 'Linux (DEB):',
            linuxLi1:
                'Guarde o seu trabalho e feche o EVB Viewer e qualquer assistente que o esteja a usar antes de instalar. Instale o DEB com o gestor de pacotes ou com duplo clique no centro de software.',
            linuxLi2: 'Na pasta de transferências, execute {command} com o nome do ficheiro .deb transferido.',
            linuxLi3:
                'Depois de instalar, inicie o EVB Viewer a partir do lançador de aplicações do desktop. As instalações DEB suportadas com polkit e systemd recebem atualizações na aplicação; caso contrário a aplicação oferece uma transferência manual.',
        },
        commands: {
            openFile: 'Ficheiro → Abrir Ficheiro...',
            openRecent: 'Abrir Recente',
            convertToPdf: 'Converter para PDF...',
            exportDocx: 'Exportar documento do Word…',
            exportImages: 'Exportar imagens',
            exportMultiPageTiff: 'Exportar TIFF multipágina',
            captureRegion: 'Capturar região',
        },
        openCombine: {
            heading: 'Abrir e combinar ficheiros',
            intro: 'Use {menuPath} para abrir ficheiros suportados. Fluxos de trabalho no navegador cobrem PDFs, ficheiros DjVu e imagens comuns; desktop é melhor para limpeza de digitalizações e trabalhos maiores de junção.',
            li1: 'Tipos de ficheiro suportados incluem PDF, DjVu, PNG, JPG/JPEG, TIFF, BMP, WEBP e GIF.',
            li2: 'Pode selecionar vários PDFs, ficheiros DjVu ou imagens de uma só vez. A junção no navegador tem limite de memória; use desktop para lotes maiores.',
            li3: 'No computador, um único ficheiro mantém o nome com .pdf e um PDF combinado abre sem ser guardado; Guardar como propõe um nome como {example} junto do primeiro ficheiro selecionado.',
            li4: 'Se um documento já estiver aberto, a saída combinada abre num novo separador para que o trabalho atual permaneça intacto.',
            li5: '{openRecent} mantém histórico e inclui um comando para limpar ficheiros recentes.',
            convertIntro: 'Abra um ficheiro DjVu. Clique em {menuPath} acima da primeira página e escolha as opções de conversão.',
        },
        tabsSplits: {
            heading: 'Separadores e editor dividido',
            intro: 'Os separadores suportam reordenação por arrasto, fecho com clique do meio, indicadores de não guardado e ações contextuais.',
            li1: 'Clique com o botão direito no separador do PDF → Dividir para a direita. Os dois painéis apresentam o mesmo ficheiro.',
            li2: 'Desloque o conteúdo no painel direito. O painel esquerdo fica no mesmo sítio.',
            li3: 'Painéis divididos incluem um divisor arrastável para poder reequilibrar o espaço do layout.',
            li4: 'Feche o separador direito com ×. O separador original fica aberto.',
        },
        windowMgmt: {
            heading: 'Gestão de janelas',
            intro: 'O EVB Viewer pode mover separadores entre janelas nativas e unir espaços de trabalho inteiros.',
            li1: '{menuPath} destaca o separador atual.',
            li2: '{menuPath} transfere o separador para outra janela EVB Viewer aberta.',
            li3: '{menuPath} move todos os separadores para uma janela de destino selecionada.',
            li4: 'Quando uma transferência esvazia uma janela de origem, essa janela fecha automaticamente.',
            li5: 'O menu de contexto do separador inclui comandos por separador para mover para outra janela.',
        },
        pagesPanel: {
            heading: 'Painel de páginas e ordenação',
            li1: 'Clique numa miniatura para saltar para uma página.',
            li2: 'Use {shift} + clique para seleção de intervalo e {cmdCtrl} + clique para alternar seleção múltipla.',
            li3: 'A barra de ferramentas de seleção suporta rodar, extrair para novo PDF, exportar páginas, eliminar e desselecionar rapidamente.',
            li4: 'Clique com o botão direito nas miniaturas selecionadas para ações de contexto de página: inserir antes/depois, selecionar tudo, inverter seleção.',
            li5: 'Arraste miniaturas para reordenar páginas.',
            li6: 'Largue ficheiros externos entre miniaturas para inserir páginas diretamente no documento.',
        },
        annotations: {
            heading: 'Anotações e notas',
            intro: 'O painel de anotações fornece ferramentas de criação, controlos de estilo e gestão de notas.',
            li1: 'As ferramentas incluem texto livre, desenho à mão livre, nota adesiva, realce, sublinhado, linha ondulada, riscado, retângulo, círculo, linha e seta. O modo de mesa digitalizadora mantém as ferramentas ativas com espessura fixa (sem sensibilidade à pressão da caneta).',
            li2: 'O editor de estilo controla cor da ferramenta, traço/preenchimento, espessura e tamanho do texto quando relevante.',
            li3: 'Notas adesivas podem ser criadas a partir de texto selecionado ou colocadas em qualquer posição numa página.',
            li4: 'A lista de notas suporta filtragem, foco rápido, cópia de texto e ações de eliminação.',
            li5: 'Um duplo clique numa nota abre a sua janela pop-up de nota para edição focada.',
        },
        bookmarksPanelSection: {
            heading: 'Painel de marcadores',
            li1: 'Modos de visualização: apenas nível superior, totalmente expandido ou caminho atual expandido.',
            li2: 'O modo de edição permite criação de marcadores, renomeação, inserção de irmão/filho e eliminação.',
            li3: 'Ações de contexto de marcadores incluem negrito, itálico e cor de texto personalizada.',
            li4: 'O intervalo de estilo permite definir estilo num marcador inicial e aplicar a um intervalo contíguo.',
            li5: 'Na aplicação para computador, escolha Editar marcadores. Arraste a pega pontilhada para alterar a ordem ou o nível dos marcadores.',
        },
        search: {
            heading: 'Pesquisa e navegação',
            li1: 'Prima {shortcut} para saltar para o separador de pesquisa na barra lateral.',
            li2: 'A pesquisa percorre páginas e mostra progresso durante a indexação de documentos grandes.',
            li3: 'Use {enter} para a próxima correspondência e {shiftEnter} para a anterior.',
            li4: 'Clique em qualquer resultado de pesquisa para ir diretamente para essa correspondência no documento.',
            li5: 'O menu suspenso de página controla saltos rápidos de página e funciona com rótulos de página personalizados.',
        },
        ocrExport: {
            heading: 'OCR e exportações',
            intro: 'Limpe as páginas digitalizadas antes de iniciar o reconhecimento de texto. Ambas as funções estão disponíveis no navegador, na extensão para o Chrome e na aplicação para computador.',
            li1: 'O pop-up de OCR suporta modos de todas as páginas, página atual ou intervalo personalizado.',
            li2: 'Pesquise idiomas por nome ou código; o seletor agrupa-os em Selecionados, Instalados e Disponíveis para transferir.',
            li3: 'Pode cancelar OCR em execução e monitorizar o progresso página a página.',
            li4: 'Depois de o OCR terminar, o documento fica pesquisável e pronto para exportação de texto.',
            li5: '{command} está disponível no menu Ficheiro, em Mais ferramentas, em Rever texto e na janela de OCR após o reconhecimento.',
            li6: '{exportImages} e {exportTiff} fornecem seleção de âmbito de página (todas/atual/intervalo/selecionadas).',
            li7: '{captureRegion} copia uma região selecionada para a área de transferência; prima {esc} para cancelar o modo de captura.',
        },
        menusShortcuts: {
            heading: 'Menus e atalhos',
            menuCol: 'Menu',
            menuActionsCol: 'O que controla',
            actionCol: 'Ação',
            shortcutCol: 'Atalho',
            menuFile: 'Ficheiro',
            menuFileActions:
                'Abrir ficheiro, Abrir recente, Combinar ficheiros em PDF, Guardar, Guardar como, Imprimir, Exportar PDF… (computador), Exportar documento do Word/Imagens/TIFF, manutenção de PDF, Novo separador, Reabrir separador fechado, Fechar separador',
            menuActions: 'Editar',
            menuActionsActions:
                'Anular, Refazer, Cortar, Copiar, Copiar como parágrafos, Colar, Selecionar tudo, Procurar / Procurar seguinte / Procurar anterior',
            menuPages: 'Páginas',
            menuPagesActions:
                'Eliminar, extrair, rodar, inserir, Inserir página em branco (computador), recortar, igualar tamanhos de página e numerar páginas',
            menuView: 'Vista',
            menuViewActions:
                'Zoom, disposição de páginas, Páginas da direita para a esquerda (computador), rodar vista, navegação de páginas, Mão/Seleção de texto, Capturar região, Barra lateral, Ecrã inteiro, dividir e maximizar painéis, Modo de mesa digitalizadora, Novo quadro branco',
            menuAnnotate: 'Anotar',
            menuAnnotateActions:
                'Painel Anotações (realçar, sublinhar, riscar, linha ondulada, texto, desenhar, formas), Adicionar nota, Inserir imagem do ficheiro, Colar imagem da área de transferência',
            menuScanOcr: 'Digitalização e OCR',
            menuScanOcrActions: 'Limpar digitalização, Reconhecer texto (OCR), Rever texto',
            menuWindow: 'Janela',
            menuWindowActions: 'Mover um separador para uma janela nova ou existente ou juntar janelas',
            menuHelp: 'Ajuda',
            menuHelpActions:
                'Guia do utilizador, Atalhos de teclado, Comunicar um problema, Resolução de problemas (Gestor de tarefas e registos), Agradecimentos e Verificar atualizações / Sobre o EVB Viewer (Windows/Linux)',
            shortcutOpenFile: 'Abrir ficheiro',
            shortcutSave: 'Guardar',
            shortcutSaveAs: 'Guardar como',
            shortcutExportDocx: 'Exportar documento do Word',
            shortcutNewTab: 'Novo separador',
            shortcutCloseTab: 'Fechar separador',
            shortcutUndo: 'Anular',
            shortcutRedo: 'Refazer',
            shortcutZoomIn: 'Ampliar',
            shortcutZoomOut: 'Reduzir',
            shortcutActualSize: 'Tamanho real',
            shortcutFitWidth: 'Ajustar à largura',
            shortcutFitHeight: 'Ajustar à altura',
            shortcutSplitEditor: 'Novo painel à direita',
            shortcutFind: 'Encontrar no documento',
            shortcutCycleTabs: 'Alternar separadores',
            contextMenuNote:
                'A maioria dos controlos de edição e layout está disponível tanto nos menus como nos menus de contexto de separador/página.',
            repoNote: 'Para bugs e pedidos de funcionalidades, veja o repositório do projeto.',
        },
        accessibility: {
            heading: 'Leitores de ecrã e acesso por teclado',
            intro: 'A aplicação desktop expõe os menus, a barra de ferramentas, a barra lateral, as Definições, as caixas de diálogo e as páginas PDF visíveis aos leitores de ecrã do sistema (VoiceOver no macOS, Narrador e NVDA no Windows, Orca no Linux).',
            li1: 'Os PDF com etiquetas expõem títulos, ligações, figuras com texto alternativo e blocos de texto; os PDF sem etiquetas expõem o texto por ordem de leitura, e as anotações da página são expostas após o texto da página, além da barra lateral Anotações.',
            li2: 'Pode selecionar texto de PDF e DjVu com um leitor de ecrã, quando o texto está disponível. As digitalizações apenas de imagem precisam de OCR primeiro. Na Limpeza de digitalizações, coloque o foco numa pega e mova-a com as teclas de seta. Use Shift para mover mais de cada vez.',
            li3: 'As verificações automáticas da árvore de acessibilidade passam; os testes práticos de leitura por voz no VoiceOver, Narrador, NVDA e Orca continuam em curso.',
        },
        license: {
            heading: 'Licença',
            text: 'MIT. Copyright © 2026 Eugene Barsky.',
        },
    },
} as const;
