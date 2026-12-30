export default {
    app: {
        title: 'EVB Viewer',
        description:
            'Ferramentas offline para limpar digitalizações brutas e arquivos DjVu, fazer OCR, adicionar anotações e exportar PDFs no navegador e no macOS, Windows, Linux e Android. Gratuito e com licença MIT.',
    },
    header: {
        nav: {
            home: 'Início',
            features: 'Recursos',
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
        features: 'Recursos',
        viewSource: 'Ver código-fonte',
        privacy: 'Privacidade',
        license: 'Licença MIT',
        linksLabel: 'Links do site',
        sentryAcknowledgement: {
            message: 'Agradecemos à Sentry por apoiar o EVB Viewer por meio de seu programa de código aberto.',
            linkLabel: 'Saiba mais sobre a Sentry para código aberto',
        },
    },
    tutorials: {
        computer: 'Computador',
        phone: 'Navegador no celular',
        android: 'Aplicativo para Android',
        mac: 'Aplicativo para Mac',
        browser: 'Navegador',
        written: 'Guia escrito',
        silent: 'Vídeo sem som',
        english: 'O vídeo mostra a interface em inglês.',
        progress: 'Etapa {current} de {count}',
        steps: 'Passo a passo',
        enlarged: 'Detalhe ampliado',
        previous: 'Etapa anterior',
        next: 'Próxima etapa',
        replay: 'Repetir etapa',
        speed: 'Velocidade',
        expand: 'Ampliar o guia',
        collapse: 'Reduzir o guia',
        unavailable: 'Ainda não há guia para esta interface. Escolha outra opção.',
        failed: 'Vídeo indisponível. Siga as etapas abaixo.',
        related: 'Guia relacionado',
        layout: 'Interface',
        original: 'No vídeo',
        wide: 'Na barra de ferramentas larga, clique na tesoura.',
        title: 'Tutoriais',
        overview: 'Vídeos curtos e instruções passo a passo para o EVB Viewer.',
        copy: 'Copiar link',
        copied: 'Link copiado',
        manualCopy: 'Copie este link manualmente:',
        search: 'Buscar tutorial',
        empty: 'Nenhum resultado. Tente outra palavra.',
        reset: 'Mostrar todos os tutoriais',
        pages: 'Organizar páginas',
        reading: 'Leitura e navegação',
        scans: 'Limpar digitalizações e reconhecer texto',
        share: 'Anotar e compartilhar',
        files: 'Converter e reparar arquivos',
        extractPages: {
            title: 'Selecionar e extrair páginas de um PDF',
        },
    },
    home: {
        seo: {
            title: 'Aplicativo web EVB Viewer e downloads desktop',
            description:
                'Use o EVB Viewer na web ou baixe-o para Android, macOS, Windows ou Linux. Abra digitalizações, execute o OCR e salve PDFs pesquisáveis.',
            ogTitle: 'EVB Viewer para trabalho com documentos web e desktop',
        },
        hero: {
            lede: 'O EVB Viewer limpa digitalizações brutas e arquivos DjVu, reconhece o texto e salva PDFs pesquisáveis e com anotações. Funciona offline no macOS, Windows e Linux, é gratuito e tem licença MIT.',
            title: 'Transforme digitalizações brutas em PDFs pesquisáveis',
            iosWebApp: 'No iPhone ou iPad, use o aplicativo web.',
            legacyWindowsWebApp: 'No Windows 7, 8 ou 8.1, use o aplicativo web no Firefox 115 ESR.',
            downloadFor: 'Baixar para {platform}',
            downloadInstaller: 'Baixar {installerLabel}',
            browseInstallers: 'Ver todos os instaladores',
            chromeExtension: 'Extensão Chrome',
            openInBrowser: 'Usar no navegador',
        },
        film: {
            ariaLabel: 'Após o reconhecimento do texto em alemão do livro de 1880, o EVB Viewer encontra duas ocorrências de “Edessa”.',
            play: 'Reproduzir gravação',
            pause: 'Pausar gravação',
            position: 'Posição da gravação',
            caption: 'Limpamos as páginas digitalizadas de um livro de 1880, reconhecemos o texto em alemão e buscamos “Edessa”.',
        },
        installers: {
            loading: 'Carregando links da versão mais recente...',
            error: 'Não foi possível carregar os artefatos da versão agora.',
            retry: 'Tentar novamente',
            stableRelease: 'Versão estável no GitHub',
            nightly: {
                title: 'Downloads Nightly',
                hint: 'As versões de teste podem conter erros. Para uso diário, escolha o download normal acima.',
                androidHint: 'No Android, só é possível voltar a instalar a versão estável quando houver uma versão estável mais recente.',
                all: 'Todos os downloads e notas da versão Nightly no GitHub',
            },
            noArtifacts: 'Nenhum artefato de instalador encontrado na versão mais recente.',
            recommended: 'Recomendado',
            mirror: 'Espelho',
            store: {
                title: 'Microsoft Store',
                detail: 'Aplicativo Windows assinado pela Microsoft',
                meta: 'Atualizações automáticas pela Store',
                ariaLabel: 'Baixar o EVB Viewer pela Microsoft Store',
            },
            chromeStore: {
                title: 'Chrome Web Store',
                detail: 'Visualizador de PDF e DjVu para o Chrome',
                meta: 'Atualizações automáticas pela Web Store',
                ariaLabel: 'Baixar o EVB Viewer pela Chrome Web Store',
            },
            packageSize: '{package} · {size}',
            android: {
                verify: 'Instalar e verificar o APK',
                certificate: 'Certificado de assinatura (SHA-256)',
                copy: 'Copiar',
                copied: 'Copiado',
            },
            platformHint: {
                android: 'Para celulares e tablets ARM64 com Android 10 ou superior.',
                macos: 'Para Macs com Apple Silicon (chips da série M) e macOS 14 ou posterior.',
                windows:
                    'Para Windows 10 (versão 1803 ou posterior) e Windows 11. A maioria dos PCs Windows usa Intel/AMD 64-bit; escolha ARM64 para dispositivos Snapdragon ou ARM.',
                linux: 'Pacotes DEB para Ubuntu 22.04, Debian 12 ou posteriores e distribuições derivadas.',
                chrome: 'Substitui o visualizador de PDF do Chrome e abre links DjVu diretamente no Chrome 128+ e navegadores Chromium.',
                default: 'Escolha a build que corresponde ao seu sistema operacional e processador.',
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
                androidArm64: 'Android 10 ou superior · ARM64',
                linuxDeb: 'Pacote Ubuntu/Debian',
                macosArm64: 'Para Macs com chip M',
                windowsArm64: 'Para PCs Snapdragon e ARM',
                windowsX64: 'Para a maioria dos PCs Intel/AMD',
            },
        },
        features: {
            title: 'O que ele faz',
            items: {
                cleanup: {
                    title: 'Limpeza de digitalizações',
                    text: 'Endireita, remove manchas, binariza, recorta e separa páginas duplas com um mecanismo nativo, com comparação de antes e depois em cada página.',
                },
                ocr: {
                    title: 'Reconhecimento de texto em mais de 30 idiomas',
                    text: 'Com o reconhecimento óptico de caracteres (OCR), você pode pesquisar e copiar o texto de páginas digitalizadas.',
                },
                search: {
                    title: 'Busca e navegação',
                    text: 'Pesquise o texto reconhecido em todas as páginas, pule entre resultados e navegue por miniaturas, marcadores, abas e visualizações divididas.',
                },
                annotate: {
                    title: 'Anotações no arquivo',
                    text: 'Destaque, sublinhe, risque, desenhe e adicione notas. As anotações são salvas no próprio PDF.',
                },
                pages: {
                    title: 'Trabalho com páginas',
                    text: 'Exclua, extraia, reordene, gire e recorte páginas, ou combine PDFs, arquivos DjVu e imagens em um único PDF.',
                },
                export: {
                    title: 'Exportação',
                    text: 'Salve o documento em PDF, as páginas em PNG, JPG ou TIFF e o texto em DOCX.',
                },
            },
        },
        audience: {
            title: 'Para quem é',
            items: {
                archives: {
                    title: 'Arquivos e bibliotecas',
                    text: 'Transforme lotes de digitalizações brutas em PDFs limpos e pesquisáveis, prontos para catalogar e compartilhar.',
                },
                scholars: {
                    title: 'Historiadores e filólogos',
                    text: 'Pesquise edições antigas no idioma original e mantenha suas notas na página.',
                },
                students: {
                    title: 'Estudantes e pesquisadores',
                    text: 'Reúna fontes, destaque trechos e exporte as páginas que você cita.',
                },
                personal: {
                    title: 'Bibliotecas pessoais de digitalizações',
                    text: 'Limpe livros digitalizados e arquivos DjVu em casa, offline, sem enviar nada.',
                },
            },
        },
        faq: {
            title: 'Perguntas',
            items: {
                free: {
                    question: 'É gratuito?',
                    answer: 'Sim. O EVB Viewer é gratuito e de código aberto sob a licença MIT, sem anúncios, contas ou assinaturas.',
                },
                files: {
                    question: 'Meus documentos são enviados para algum lugar?',
                    answer: 'O EVB Viewer processa os arquivos no seu dispositivo. Se você usar o assistente de IA, ele poderá enviar conteúdo do documento ao provedor escolhido.',
                },
                languages: {
                    question: 'Quais idiomas o OCR reconhece?',
                    answer: 'Mais de 30, incluindo português, inglês, alemão, francês, russo, grego, hebraico, árabe e siríaco. Cada modelo de idioma é baixado uma única vez, no primeiro uso, e depois funciona offline.',
                },
                formats: {
                    question: 'Quais arquivos ele abre?',
                    answer: 'PDF, DjVu, PNG, JPEG, TIFF, BMP, WebP e GIF. Você pode combinar vários em um único PDF.',
                },
                browser: {
                    question: 'Posso usar sem instalar nada?',
                    answer: 'Sim, em {webAppUrl}. O aplicativo web abre PDFs, arquivos DjVu e imagens locais, faz OCR nos mesmos idiomas do aplicativo para desktop e edita, salva, combina e otimiza documentos grandes. A limpeza da digitalização abre um novo PDF sem alterar o arquivo original.',
                },
                chromeExtension: {
                    question: 'Existe uma extensão para o Chrome?',
                    answer: 'Sim, na Chrome Web Store. Ela substitui o visualizador de PDF integrado do Chrome e abre links PDF e DjVu diretamente no EVB Viewer com pesquisa, anotações, edição de páginas, OCR e limpeza de digitalizações, mantendo tudo localmente no navegador. Ative “Permitir acesso a URLs de arquivo” nas configurações da extensão do Chrome para abrir também arquivos locais.',
                },
                assistant: {
                    question: 'Ele usa IA?',
                    answer: 'O EVB Assistant é opcional e vem desativado por padrão. Se ativado, ele usa sua própria conta do Codex, Claude ou Pi e pode expor um servidor MCP local; limpeza de digitalizações, OCR, busca e exportação nunca usam o assistente.',
                },
            },
        },
        entryPoints: {
            heading: 'Qual versão escolher?',
            description:
                'Comece no aplicativo web para arquivos locais rápidos, adicione a extensão para o Chrome para abrir links PDF e DjVu diretamente no Chrome ou instale o aplicativo desktop para integração nativa com o SO e tarefas mais pesadas.',
            web: {
                title: 'Aplicativo web',
                description:
                    'Melhor para abrir PDFs, arquivos DjVu e imagens comuns imediatamente, depois revisar, anotar e exportar sem instalar nada.',
                point1: 'Abra PDFs, arquivos DjVu e imagens',
                point2: 'Sem instalação nem atualizações manuais',
                point3: 'Limpe digitalizações, reconheça o texto e edite as páginas',
            },
            chromeExtension: {
                title: 'Extensão para o Chrome',
                description:
                    'Ideal quando você abre links PDF e DjVu no Chrome e quer que o EVB Viewer substitua o visualizador integrado.',
                point1: 'Substitui o visualizador de PDF do Chrome e abre links DjVu',
                point2: 'Executa localmente pesquisa, anotações, edição de páginas, OCR e limpeza de digitalizações',
                point3: 'Acesso opcional a arquivos locais e modo anônimo nas configurações do Chrome',
            },
            desktop: {
                title: 'Aplicativo desktop',
                description:
                    'Use o aplicativo para computador para trabalhar com arquivos grandes ou juntar muitos documentos em um único PDF.',
                point1: 'Limpeza de digitalizações antes do OCR',
                point2: 'Trabalhos maiores de mesclagem e exportação',
                point3: 'Diálogos nativos do desktop e integração com SO',
            },
        },
        explore: {
            heading: 'Explore o produto em contexto',
            description: 'Use as páginas detalhadas para orientação sobre recursos do navegador vs. desktop e um guia prático do usuário.',
        },
    },
    features: {
        seo: {
            title: 'Recursos do EVB Viewer para navegador e desktop',
            ogTitle: 'Visão geral de recursos do EVB Viewer',
            ogDescription:
                'Limpe as digitalizações, reconheça o texto e edite arquivos PDF. Compare as funções do navegador e do aplicativo para computador.',
        },
        hero: {
            badge: 'Limpeza nativa de digitalizações e OCR',
            title: 'Limpe digitalizações brutas, depois pesquise e anote o PDF',
            subtitle:
                'Endireite as páginas, remova manchas e separe as páginas duplas. O reconhecimento de texto está disponível em mais de 30 idiomas, tanto no navegador quanto no aplicativo para computador.',
        },
        capabilities: {
            heading: 'Capacidades principais do espaço de trabalho',
            description:
                'Leia, revise, anote, reorganize e exporte documentos em um espaço de trabalho e escolha o ambiente que se adequa ao trabalho.',
        },
        cards: {
            pdfDjvu: {
                title: 'PDF, imagens e DjVu onde couber',
                description:
                    'Fluxos de trabalho do navegador abrem PDFs, arquivos DjVu e imagens comuns locais. O aplicativo desktop evita limites de memória do navegador em trabalhos mais pesados.',
            },
            ocr: {
                title: 'Pesquisar em documentos digitalizados',
                description:
                    'O texto é reconhecido no seu dispositivo. Salve o PDF para pesquisar palavras quando abrir o arquivo novamente.',
            },
            annotations: {
                title: 'Ferramentas de anotação profundas',
                description: 'Destaque, sublinhe, tache, desenhe, coloque notas e mantenha o trabalho de revisão dentro do arquivo.',
            },
            pages: {
                title: 'Operações de página',
                description:
                    'Exclua, extraia, reordene, gire, recorte e capture páginas. Mesclagens no navegador são limitadas por memória; desktop é melhor para lotes grandes.',
            },
            workspace: {
                title: 'Gerenciamento do espaço de trabalho',
                description:
                    'Use abas, layouts divididos, marcadores, pesquisa e painéis laterais focados em vez de alternar entre ferramentas.',
            },
            exports: {
                title: 'Múltiplos destinos de exportação',
                description: 'Exporte para PDF, PNG, JPG, TIFF e DOCX do mesmo espaço de trabalho que lidou com revisão e edições.',
            },
        },
        workflow: {
            heading: 'Como o produto se encaixa no trabalho real',
            description:
                'Uma sessão típica do EVB Viewer começa com trabalho rápido no navegador e migra para o desktop para tarefas maiores.',
            load: {
                title: 'Comece no navegador',
                body: 'Abra um PDF, arquivo DjVu ou imagem local imediatamente quando a instalação atrasaria a tarefa.',
            },
            review: {
                title: 'Revise e anote',
                body: 'Pesquise, comente, destaque, compare e reorganize páginas sem sair do espaço de trabalho.',
            },
            edit: {
                title: 'Use o aplicativo desktop para tarefas maiores',
                body: 'Instale o aplicativo desktop para integração nativa com SO e trabalhos maiores de mesclagem/exportação.',
            },
            export: {
                title: 'Exporte o resultado',
                body: 'Salve o resultado no formato que o fluxo de trabalho precisa em vez de reconstruir o documento em outro lugar.',
            },
        },
        platforms: {
            heading: 'Requisitos do sistema',
            description: 'Veja qual versão funciona no seu dispositivo e como instalá-la.',
            colOs: 'Plataforma',
            colArch: 'Requisitos',
            colInstallers: 'Instalação',
            web: 'Aplicativo web',
            webArch: 'Chrome ou Edge 128+, Firefox 115+, Safari 17.4+',
            webInstallers: 'Sem instalação',
            unsupportedNote:
                'O aplicativo para desktop não funciona no Windows 7, 8 ou 8.1 nem em Macs com Intel. No Windows 7, 8 e 8.1, use o aplicativo web no Firefox 115 ESR. Em navegadores sem acesso ao sistema de arquivos, como Firefox e Safari, salvar baixa uma cópia.',
            chrome: 'Chrome',
            chromeExtension: 'Extensão para o Chrome',
            chromeArch: 'Chrome 128+ e navegadores Chromium',
            chromeInstallers: 'Chrome Web Store',
            macOs: 'macOS',
            macArch: 'macOS 14 ou posterior, Apple Silicon',
            macInstallers: 'DMG assinado, atualizações no aplicativo',
            windows: 'Windows',
            winArch: 'Windows 10 (versão 1803 ou posterior) ou Windows 11, x64 ou ARM64',
            winInstallers: 'NSIS setup EXE, atualizações no aplicativo',
            linux: 'Linux',
            linuxArch: 'glibc 2.35 ou posterior (Ubuntu 22.04, Debian 12 ou posteriores), x64 ou ARM64',
            android: 'Android',
            androidArch: 'Android 10 ou posterior, ARM64',
            androidInstallers: 'APK assinado, atualizações no aplicativo',
            linuxInstallers: 'DEB, atualizações no aplicativo em instalações compatíveis',
        },
    },
    docs: {
        seo: {
            title: 'Documentação do EVB Viewer para fluxos no navegador e no desktop',
            ogTitle: 'Guia do usuário do EVB Viewer',
            ogDescription:
                'Aprenda a abrir arquivos, limpar páginas digitalizadas e reconhecer o texto no navegador ou no aplicativo para computador.',
        },
        hero: {
            title: 'Guias para o aplicativo web e o aplicativo desktop',
            subtitle:
                'Comece com o aplicativo web para trabalho rápido com PDF, DjVu e imagens locais, incluindo OCR, depois migre para o aplicativo desktop para integração nativa com SO ou trabalhos maiores de mesclagem/exportação.',
        },
        guideCardAction: 'Ir para seção',
        browserQuickstart: {
            heading: 'Início rápido no navegador',
            intro: 'Use o aplicativo web quando o trabalho começa com um PDF, arquivo DjVu ou imagem comum local e você quer agir imediatamente.',
            li1: 'Abra um PDF, arquivo DjVu ou imagem suportada diretamente no espaço de trabalho do navegador.',
            li2: 'Use pesquisa, notas, destaques, reordenação de páginas, recorte, OCR e exportação sem instalar o aplicativo desktop. Deixe lotes de mesclagem muito grandes para o desktop.',
            li3: 'Fluxos de trabalho do navegador são melhores para arquivos leves, ciclos rápidos de revisão e lotes de mesclagem limitados.',
            li4: 'O OCR no navegador lê os mesmos idiomas do aplicativo desktop. Você pode limpar as digitalizações no navegador antes de executar o OCR.',
        },
        chromeExtension: {
            heading: 'Extensão para o Chrome',
            intro: 'Instale o EVB Viewer pela Chrome Web Store para substituir o visualizador de PDF integrado do Chrome e abrir links PDF e DjVu diretamente no espaço de trabalho do EVB Viewer.',
            li1: 'Abre links da web para arquivos PDF e DjVu no EVB Viewer mantendo o endereço do documento na barra de URL do Chrome.',
            li2: 'Executa localmente pesquisa, anotações, edição de páginas, OCR, limpeza de digitalizações e conversão de DjVu para PDF no armazenamento da extensão.',
            li3: 'Use “Abrir no Chrome” enquanto o arquivo carrega para devolver a aba ao Chrome, ou salve uma cópia na pasta Downloads pela barra de status.',
            li4: 'Para abrir arquivos locais do disco, acesse {extensionsUrl}, abra os detalhes do EVB Viewer e ative {allowFileUrls}. Ative {allowIncognito} para usar em janelas anônimas.',
            allowFileUrlsLabel: 'Permitir acesso a URLs de arquivo',
            allowIncognitoLabel: 'Permitir na navegação anônima',
            action: 'Instalar pela Chrome Web Store',
        },
        bookmarks: {
            title: 'Nesta página',
            browserQuickstart: 'Início rápido no navegador',
            chromeExtension: 'Extensão para o Chrome',
            workspaceOverview: 'Visão geral do espaço de trabalho',
            unsignedInstallation: 'Instalação',
            openAndCombine: 'Abrir e combinar arquivos',
            tabsAndSplits: 'Abas e editor dividido',
            pagesPanel: 'Painel de páginas e ordenação',
            annotationsNotes: 'Anotações e notas',
            ocrExport: 'OCR e exportações',
            menusShortcuts: 'Menus e atalhos',
            accessibility: 'Leitores de tela e acesso por teclado',
            license: 'Licença',
        },
        workspace: {
            heading: 'Visão geral do espaço de trabalho',
            intro: 'No navegador e no aplicativo para computador, você pode abrir PDFs, arquivos DjVu e imagens, limpar as páginas digitalizadas e reconhecer o texto.',
            li1: 'Topo: barra de abas para abrir, reordenar, dividir e mover abas.',
            li2: 'Abaixo das abas: barra de ferramentas para salvar, imprimir, desfazer/refazer, zoom, modo seleção/mão, anotações, Digitalização e OCR, Localizar, Mais ferramentas e Configurações.',
            li3: 'Centro: visualizador de documentos com layout de página única ou páginas opostas. No computador, Exibir → Ocultar as margens oculta margens brancas largas durante a leitura sem alterar o arquivo.',
            li4: 'Painel lateral esquerdo: painéis de anotações, páginas, marcadores e pesquisa. No computador, PDFs com arquivos anexados também mostram Anexos, onde você pode salvar um arquivo ou usar Salvar tudo… em uma pasta.',
            bookmarksDrag:
                'Arraste a alça pontilhada para alterar a ordem ou o nível dos marcadores. No navegador, escolha primeiro Editar marcadores.',
            li5: 'Barra de status inferior: caminho do arquivo, tamanho do arquivo, zoom, estado de salvamento e “Mostrar na pasta”.',
        },
        unsigned: {
            heading: 'Instalando builds desktop',
            intro: 'Baixe a versão para o seu computador no site do EVB Viewer ou na página oficial de versões no GitHub.',
            li1: 'Sempre instale arquivos publicados nos lançamentos do {repo}.',
            li2: 'O Windows SmartScreen pode exibir um aviso para o instalador EXE autônomo; siga as etapas do Windows abaixo se isso acontecer.',
            macosHeading: 'macOS (DMG):',
            macosLi1: 'Abra o DMG e arraste o EVB Viewer para a pasta Applications.',
            macosLi2:
                'As compilações para macOS são assinadas com Developer ID e autenticadas pela Apple. Inicie o EVB Viewer pela pasta Applications. Se não puder atualizar essa cópia, peça a um administrador ou instale uma cópia na pasta Applications dentro da sua pasta pessoal.',
            windowsHeading: 'Windows (EXE):',
            windowsLi1: 'Execute o instalador EXE da pasta Downloads.',
            windowsLi2: 'Se o SmartScreen aparecer, clique em {moreInfo}, depois em {runAnyway}.',
            windowsLi3:
                'Conclua a instalação e inicie o EVB Viewer pelo Menu Iniciar ou atalho da área de trabalho. Futuras atualizações são instaladas no aplicativo.',
            androidHeading: 'Instalação no Android',
            androidSource: 'Baixe o APK assinado na página de downloads do EVB Viewer. O aplicativo não é distribuído pelo Google Play.',
            androidVerify:
                'Use o AppVerifier ou execute {command} e compare a impressão digital SHA-256 do certificado de assinatura com a da página de downloads.',
            androidInstall:
                'Permita que o navegador instale apps desconhecidos, abra o APK e toque em Instalar. Em seguida, você pode revogar a permissão.',
            androidUpdates: 'Você receberá as próximas atualizações no aplicativo.',
            androidOcr: 'Os modelos de OCR são baixados na primeira vez que você usa cada idioma.',
            linuxHeading: 'Linux (DEB):',
            linuxLi1:
                'Salve seu trabalho e feche o EVB Viewer e qualquer assistente que o esteja usando antes de instalar. Instale o DEB com seu gerenciador de pacotes ou clicando duas vezes nele na central de software.',
            linuxLi2: 'Na pasta de downloads, execute {command} com o nome do arquivo .deb baixado.',
            linuxLi3:
                'Após a instalação, inicie o EVB Viewer pelo lançador de aplicativos do desktop. Instalações DEB compatíveis com polkit e systemd recebem atualizações no aplicativo; caso contrário, o aplicativo oferece o download manual.',
        },
        commands: {
            openFile: 'Arquivo → Abrir Arquivo...',
            openRecent: 'Abrir Recente',
            convertToPdf: 'Converter para PDF...',
            exportDocx: 'Exportar documento do Word…',
            exportImages: 'Exportar imagens',
            exportMultiPageTiff: 'Exportar TIFF multipágina',
            captureRegion: 'Capturar região',
        },
        openCombine: {
            heading: 'Abrir e combinar arquivos',
            intro: 'Use {menuPath} para abrir arquivos suportados. Fluxos de trabalho do navegador cobrem PDFs, arquivos DjVu e imagens comuns; desktop é melhor para limpeza de digitalizações e trabalhos de mesclagem maiores.',
            li1: 'Tipos de arquivo suportados incluem PDF, DjVu, PNG, JPG/JPEG, TIFF, BMP, WEBP e GIF.',
            li2: 'Você pode selecionar múltiplos PDFs, arquivos DjVu ou imagens de uma vez. A mesclagem no navegador tem limite de memória; use desktop para lotes maiores.',
            li3: 'No desktop, um único arquivo mantém seu nome com .pdf e um PDF combinado abre sem ser salvo; Salvar como propõe um nome como {example} ao lado do primeiro arquivo selecionado.',
            li4: 'No computador, a lista de combinação mostra quantas páginas cada arquivo tem, mantém a lista quando você olha outra página e continua rodando enquanto você lê. O resultado combinado abre em uma nova aba para que o trabalho atual permaneça intacto.',
            li5: '{openRecent} mantém histórico e inclui um comando para limpar arquivos recentes. No computador, os livros reabrem de onde você parou; desative “Reabrir os documentos de onde parei” em Configurações se preferir a primeira página.',
            convertIntro: 'Abra um arquivo DjVu. Clique em {menuPath} acima da primeira página e escolha as opções de conversão.',
        },
        tabsSplits: {
            heading: 'Abas e editor dividido',
            intro: 'As abas suportam reordenação por arrasto, fechamento com clique do meio, indicadores de não salvo e ações contextuais.',
            li1: 'Clique com o botão direito na aba do PDF → Dividir para a direita. Os dois painéis mostram o mesmo arquivo.',
            li2: 'Role a página no painel direito. A página do lado esquerdo não se move.',
            li3: 'Painéis divididos incluem um divisor arrastável para que você possa reequilibrar o espaço do layout.',
            li4: 'Feche a aba da direita com ×. A aba original permanece aberta.',
        },
        pagesPanel: {
            heading: 'Painel de páginas e ordenação',
            li1: 'Clique em uma miniatura para ir para uma página.',
            li2: 'Use {shift} + clique para seleção de intervalo e {cmdCtrl} + clique para alternar seleção múltipla.',
            li3: 'A barra de ferramentas de seleção suporta girar, extrair para novo PDF, exportar páginas, excluir e desmarcar rapidamente.',
            li4: 'Clique com o botão direito nas miniaturas selecionadas para ações de contexto de página: inserir antes/depois, selecionar tudo, inverter seleção.',
            li5: 'Arraste miniaturas para reordenar páginas.',
            li6: 'Solte arquivos externos entre miniaturas para inserir páginas diretamente no documento.',
            li7: 'No computador, Páginas → Dividir páginas em duas divide páginas duplas digitalizadas em duas páginas no PDF aberto, e Páginas → Juntar duas páginas em uma coloca pares de páginas lado a lado em um novo PDF.',
        },
        annotations: {
            heading: 'Anotações e notas',
            intro: 'O painel de anotações fornece ferramentas de criação, controles de estilo e gerenciamento de notas.',
            li1: 'As ferramentas incluem texto livre, desenho à mão livre, nota adesiva, destaque, sublinhado, linha ondulada, tachado, retângulo, círculo, linha e seta. O modo mesa digitalizadora mantém as ferramentas ativas com espessura fixa (sem sensibilidade à pressão da caneta).',
            li2: 'O editor de estilo controla cor da ferramenta, traço/preenchimento, espessura e tamanho do texto quando relevante.',
            li3: 'Notas adesivas podem ser criadas a partir de texto selecionado ou colocadas em qualquer posição em uma página.',
            li4: 'A lista de notas suporta filtragem, foco rápido, cópia de texto e ações de exclusão.',
            li5: 'No computador, uma nota aberta fica ao lado da página, cresce enquanto você digita e rola junto com a página; Excluir nota fica no menu da nota e pode ser desfeito. No navegador, um clique duplo abre uma janela pop-up.',
        },
        ocrExport: {
            heading: 'OCR e exportações',
            intro: 'Limpe as páginas digitalizadas antes de iniciar o reconhecimento de texto. Ambas as funções estão disponíveis no navegador, na extensão do Chrome e no aplicativo para computador.',
            li1: 'O popup de OCR suporta modos de todas as páginas, página atual ou intervalo personalizado.',
            li2: 'Pesquise idiomas por nome ou código; o seletor os agrupa em Selecionados, Instalados e Disponíveis para baixar.',
            li3: 'Você pode parar o OCR em execução e acompanhar o progresso página por página. No computador, parar o reconhecimento de texto mantém as páginas já concluídas.',
            li4: 'Após a conclusão do OCR, o documento é pesquisável e pronto para exportação de texto.',
            li5: '{command} está disponível no menu Arquivo, em Mais ferramentas, em Revisar texto e na caixa de diálogo de OCR após o reconhecimento.',
            li6: '{exportImages} e {exportTiff} fornecem seleção de escopo de página (todas/atual/intervalo/selecionadas).',
            li7: '{captureRegion} copia uma região selecionada para a área de transferência; pressione {esc} para cancelar o modo de captura.',
        },
        menusShortcuts: {
            heading: 'Menus e atalhos',
            menuCol: 'Menu',
            menuActionsCol: 'O que controla',
            actionCol: 'Ação',
            shortcutCol: 'Atalho',
            menuFile: 'Arquivo',
            menuFileActions:
                'Abrir Arquivo, Abrir Recente, Combinar Arquivos em PDF, Salvar, Salvar Como, Imprimir, Exportar PDF… (computador), Exportar documento do Word/Imagens/TIFF, manutenção de PDF, Nova Aba, Reabrir Aba Fechada, Fechar Aba',
            menuActions: 'Editar',
            menuActionsActions:
                'Desfazer, Refazer, Recortar, Copiar, Copiar como parágrafos, Colar, Selecionar Tudo, Localizar / Localizar próximo / Localizar anterior',
            menuPages: 'Páginas',
            menuPagesActions:
                'Excluir, extrair, girar, inserir, Inserir página em branco, Dividir páginas em duas e Juntar duas páginas em uma (computador), recortar, igualar tamanhos de página e numerar páginas',
            menuView: 'Exibir',
            menuViewActions:
                'Zoom, disposição das páginas, Ocultar as margens (computador), Páginas da direita para a esquerda (computador), girar visualização, navegação de páginas, Mão/Seleção de texto, Capturar região, Barra lateral, Tela cheia, dividir e maximizar painéis, Modo mesa digitalizadora, Novo quadro branco',
            menuAnnotate: 'Anotar',
            menuAnnotateActions:
                'Painel Anotações (destacar, sublinhar, tachar, linha ondulada, texto, desenhar, formas), Adicionar nota, Inserir imagem do arquivo, Colar imagem da área de transferência',
            menuScanOcr: 'Digitalização e OCR',
            menuScanOcrActions: 'Limpar digitalização, Reconhecer texto (OCR), Revisar texto',
            menuWindow: 'Janela',
            menuWindowActions: 'Mover uma aba para uma janela nova ou existente ou combinar janelas',
            menuHelp: 'Ajuda',
            menuHelpActions:
                'Guia do usuário, Atalhos de teclado, Relatar um problema, Solução de problemas (Gerenciador de tarefas e logs), Agradecimentos e Verificar atualizações / Sobre o EVB Viewer (Windows/Linux)',
            shortcutOpenFile: 'Abrir arquivo',
            shortcutSave: 'Salvar',
            shortcutSaveAs: 'Salvar Como',
            shortcutExportDocx: 'Exportar documento do Word',
            shortcutNewTab: 'Nova aba',
            shortcutCloseTab: 'Fechar aba',
            shortcutUndo: 'Desfazer',
            shortcutRedo: 'Refazer',
            shortcutZoomIn: 'Ampliar',
            shortcutZoomOut: 'Reduzir',
            shortcutActualSize: 'Tamanho real',
            shortcutFitWidth: 'Ajustar à largura',
            shortcutFitHeight: 'Ajustar à altura',
            shortcutSplitEditor: 'Novo painel à direita',
            shortcutFind: 'Localizar no documento',
            shortcutCycleTabs: 'Alternar abas',
            contextMenuNote:
                'A maioria dos controles de edição e layout estão disponíveis tanto nos menus quanto nos menus de contexto de aba/página. No computador, Esc faz uma ação por vez: fecha um menu, uma caixa de diálogo ou uma nota aberta, cancela uma ferramenta ou seleção, ou sai da tela cheia.',
            repoNote: 'Para bugs e solicitações de recursos, veja o repositório do projeto.',
        },
        accessibility: {
            heading: 'Leitores de tela e acesso por teclado',
            intro: 'O aplicativo desktop expõe menus, barra de ferramentas, barra lateral, Configurações, caixas de diálogo e páginas PDF visíveis aos leitores de tela do sistema (VoiceOver no macOS, Narrador e NVDA no Windows, Orca no Linux).',
            li1: 'PDFs com tags expõem títulos, links, figuras com texto alternativo e blocos de texto; PDFs sem tags expõem o texto em ordem de leitura, e as anotações da página ficam expostas após o texto da página, além do painel Anotações.',
            li2: 'Você pode selecionar texto de PDF e DjVu com um leitor de tela, quando o texto está disponível. Digitalizações apenas de imagem exigem OCR primeiro. Na Limpeza de digitalização, coloque o foco em uma alça e mova-a com as teclas de seta. Use Shift para mover mais de cada vez.',
            li3: 'As verificações automáticas da árvore de acessibilidade passam; os testes reais com leitura em voz alta no VoiceOver, Narrador, NVDA e Orca ainda estão em andamento.',
        },
        license: {
            heading: 'Licença',
            text: 'MIT. Copyright © 2026 Eugene Barsky.',
        },
    },
} as const;
