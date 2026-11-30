# PRD: Opções avançadas para apps e jogos Windows

**Status:** implementação v1 com preferências globais editáveis

**Data:** 29/11/2026

**Escopo:** configurações por app Windows no Packlift, inspiradas nas telas Runner options e System options do Lutris

## Resumo

Adicionar aos programas Windows da biblioteca uma tela de opções por abas, com controles de runtime, compatibilidade, gráficos, desempenho e execução. A experiência deve permitir pesquisar opções, distinguir configurações herdadas das substituídas pelo app e salvar todas as mudanças juntas.

O Packlift usa Wine e UMU/GE-Proton, não o runtime do Lutris. Os nomes e comportamentos das opções devem refletir os recursos que o Packlift realmente oferece. Integrações opcionais do host não serão instaladas silenciosamente.

### Acompanhamento da implementação

A v1 implementa as quatro abas, busca, controles avançados, edição por app, migração dos flags antigos, validação, integração segura dos wrappers opcionais e preferências globais para MangoHud e GameMode. Preferências `null` herdam os valores globais; apps personalizados mantêm seus próprios valores. As demais opções continuam usando os padrões internos do Packlift. As mudanças nas preferências globais atualizam os atalhos Windows registrados. A conclusão depende de todos os jobs de CI passarem.

## Problema

Hoje a tela de um app Windows oferece configurações essenciais de inicialização e alguns interruptores do Proton, mas não oferece um lugar completo para controlar desempenho, resolução, overlays, variáveis de ambiente e compatibilidade. Usuários precisam recorrer a configurações globais ou editar comandos manualmente, o que dificulta ajustar um jogo sem afetar os demais.

## Objetivos

1. Reunir as opções de execução de cada app Windows em uma tela pesquisável e organizada.
2. Permitir que cada app herde preferências globais ou substitua apenas as opções necessárias.
3. Reaproveitar as opções já existentes sem perder configurações ao salvar.
4. Aplicar configurações com argumentos e variáveis estruturadas, sem montar comandos de shell a partir de texto livre.
5. Detectar recursos externos antes de ativá-los e explicar quando uma opção não estiver disponível.
6. Manter Wine e GE-Proton como opções distintas, com controles Proton desabilitados ou explicados quando Wine estiver selecionado.

## Não objetivos

- Garantir que todo jogo funcione ou que o anti-cheat de um jogo específico aceite Wine/Proton.
- Instalar ferramentas do sistema, runtimes, DLLs ou componentes de anti-cheat sem ação explícita do usuário.
- Criar integração com contas ou bibliotecas Steam, Lutris ou Heroic.
- Copiar literalmente opções internas do Lutris que não tenham equivalente seguro no Packlift.
- Alterar as permissões ou o sandbox do app Windows sem explicar a consequência.

## Usuários e casos de uso

- **Pessoa que ajusta um jogo específico:** quer limitar FPS ou escolher resolução sem mudar os demais jogos.
- **Pessoa com equipamento híbrido:** quer selecionar a GPU dedicada para um jogo.
- **Pessoa diagnosticando incompatibilidade:** quer desligar DXVK/FSR, ajustar esync/fsync, configurar uma DLL ou aumentar os logs.
- **Pessoa que já configurou o jogo:** quer conservar seus argumentos, ambiente, prefixo e runtime ao mudar uma opção.
- **Pessoa que usa controles herdados:** quer definir uma preferência uma vez e deixar os jogos acompanharem essa configuração.

## Escopo das telas de referência

As imagens mostram as abas **Runner options** e **System options**. A barra também mostra **Game info** e **Game options**. O plano mantém as informações e opções de inicialização que já existem nessas áreas; os controles novos desta proposta ficam nas abas Runner e System.

### Runner options

| Opção da referência | Comportamento proposto no Packlift | Disponibilidade |
| --- | --- | --- |
| Wine version | Wine, GE-Proton automático ou versão Proton detectada/instalada | Reutiliza o seletor atual; manter GE-Proton automático como padrão atual |
| Enable DXVK | Ativa a tradução Direct3D 9/10/11 via DXVK | Por runtime; respeitar os padrões atuais e mapear o estado legado `disable_dxvk` |
| Enable Esync | Ativa o esync do Proton | Proton; mapear para o estado legado `disable_esync` |
| Enable Fsync | Ativa o fsync do Proton | Proton; mapear para o estado legado `disable_fsync` |
| Enable AMD FidelityFX Super Resolution (FSR) | Ativa o FSR em modo tela cheia quando suportado pelo runner | Começar com liga/desliga; documentar requisitos e não prometer compatibilidade universal |
| Enable BattlEye Anti-Cheat | Solicita o runtime de suporte BattlEye usado pelo Proton/UMU | Controle não garante que o jogo permita Proton; informar claramente |
| Enable Easy Anti-Cheat | Solicita o runtime de suporte EAC usado pelo Proton/UMU | Controle não garante que o jogo permita Proton; informar claramente |
| DLL overrides | Lista editável de nome da DLL e modo de substituição | Aplicar ao prefixo selecionado; validar entradas antes de salvar |
| Output debugging info | Nível de diagnóstico do Wine/Proton para a próxima execução | Salvar logs em arquivo do app; não inundar a interface |

### System options

| Opção da referência | Comportamento proposto no Packlift | Dependência ou cuidado |
| --- | --- | --- |
| Disable Lutris Runtime | Não usar esse rótulo. Expor futuramente apenas um controle Packlift/UMU equivalente se houver modo suportado para escolher o runtime Linux | Não existe runtime do Lutris no Packlift. O Steam Linux Runtime do UMU não deve ser desativado por equivalência nominal |
| Prefer system libraries | Preferir bibliotecas do host somente quando o caminho atual do runner oferecer suporte explícito | Explicar o escopo; não prometer bibliotecas do host quando o app estiver isolado |
| GPU | Auto (padrão) ou GPUs detectadas | Enumerar apenas opções suportadas pelo sistema; se a detecção falhar, manter Auto |
| FPS counter (MangoHud) | Injetar MangoHud na inicialização | Mostrar indisponível quando MangoHud não estiver acessível no host/runtime |
| Enable Gamescope | Executar o jogo sob Gamescope | Detectar Gamescope no host; não instalá-lo automaticamente |
| Enable HDR (Experimental) | Solicitar HDR pelo Gamescope | Disponível somente quando Gamescope e sessão gráfica indicarem suporte; marcado como experimental |
| Game Resolution | Escolher resolução para Gamescope | Não alterar resolução do desktop; oferecer lista detectada e entrada validada |
| Window Mode | Tela cheia, janela sem borda ou janela, conforme suporte do Gamescope | Desabilitar quando Gamescope estiver desligado |
| Framerate Limiter | Definir limite FPS positivo | Desabilitar quando Gamescope estiver desligado; validar limites plausíveis |
| Restrict number of cores used | Limitar CPUs disponíveis para o processo | Implementar com ferramenta/API suportada no host; se não existir, explicar indisponibilidade |
| Enable Feral GameMode | Solicitar prioridade/perfil temporário do GameMode | Detectar `gamemoderun`/serviço disponível; não instalar nem elevar privilégio em silêncio |
| Environment variables | Tabela nome/valor aplicada somente ao app | Usar o parser de ambiente atual e preservar as variáveis já salvas |

## Requisitos funcionais

### Estrutura e experiência

- **WINOPT-01** A tela de configuração de apps Windows terá as abas **Game info**, **Game options**, **Runner options** e **System options**. As abas existentes permanecem funcionais.
- **WINOPT-02** Um campo **Search options** filtra os rótulos e grupos das abas abertas. A busca não muda nem salva valores.
- **WINOPT-03** Um controle **Advanced** alterna a exibição de opções avançadas. Opções básicas e avançadas devem continuar acessíveis por busca e teclado.
- **WINOPT-04** **Save** grava todas as alterações válidas em uma única operação. **Cancel** descarta as alterações pendentes. Fechar a janela com alterações pendentes deve pedir confirmação.
- **WINOPT-05** Controles com preferência global mostram o estado herdado; uma alteração local passa a substituir a preferência global para aquele app. Deve haver ação clara para voltar a herdar.
- **WINOPT-06** O layout deve preservar os botões principais em tamanhos de janela menores, permitir rolagem nas abas longas e evitar que nomes de runtime, caminhos e mensagens sejam truncados sem acesso ao valor completo.
- **WINOPT-07** Todos os controles devem ter rótulos acessíveis, foco visível, ordem de tabulação previsível e estado textual além da cor.

### Configuração e execução

- **WINOPT-08** Cada opção deve pertencer a um único escopo: configuração do app, preferência global, variável de ambiente, parâmetro do runner ou wrapper de sistema. O plano de execução final deve ser determinístico e registrado no log.
- **WINOPT-09** Variáveis de ambiente e DLL overrides devem ser armazenadas como pares estruturados. Não interpretar seu conteúdo como shell, comando ou caminho executável.
- **WINOPT-10** A linha de execução será montada como vetor de argumentos. Wrappers opcionais devem ser aninhados em ordem definida e sem `sh -c` com dados do usuário.
- **WINOPT-11** Antes de salvar, validar resolução, limite FPS, número de CPUs, nomes de DLL e pares `NOME=VALOR`. Erros devem indicar o campo e manter os valores editados.
- **WINOPT-12** Antes de executar um recurso opcional, confirmar sua disponibilidade. Se faltar, informar o requisito e manter o restante das opções intacto.
- **WINOPT-13** Opções exclusivas de Proton devem ficar desabilitadas em Wine, com explicação. Trocar runtime não deve apagar valores Proton já configurados.
- **WINOPT-14** As opções de FSR, anti-cheat e runtime Linux devem ser traduzidas para mecanismos suportados pela versão ativa do UMU/Proton, após validação dos nomes e efeitos. Não assumir que uma variável de ambiente usada por outro launcher é aceita pelo Packlift.
- **WINOPT-15** Salvar deve preservar configurações não relacionadas, como executável, diretório de trabalho, argumentos, prefixo isolado, game ID, variáveis já existentes e opções antigas do Proton.
- **WINOPT-16** Apps registrados antes da atualização devem continuar abrindo com seus valores atuais. Campos ausentes assumem os padrões atuais documentados; campos desconhecidos são preservados em uma edição/salvamento.

### Preferências globais

- **WINOPT-17** Preferências globais devem existir apenas para opções que tenham um padrão coerente em vários jogos. A v1 oferece defaults globais editáveis para MangoHud e GameMode; as outras opções continuam com os padrões internos do Packlift até que um padrão compartilhado seja definido.
- **WINOPT-18** Quando houver preferência global, a tela do app deve diferenciar **Herdado** de **Personalizado** e permitir restaurar o valor global por controle e por aba.
- **WINOPT-19** Não aplicar retroativamente uma nova preferência global a um campo que já esteja salvo como personalizado.

## Requisitos de interface

1. O topo contém **Cancel**, busca de opções, **Advanced** e **Save**, conforme as imagens.
2. Uma barra de abas troca entre Game info, Game options, Runner options e System options sem perder alterações pendentes.
3. As opções são agrupadas por seção, com explicações curtas para dependências e comportamentos avançados.
4. Controles dependentes são habilitados/desabilitados em conjunto: por exemplo, HDR, resolução, modo de janela e limite FPS dependem do Gamescope.
5. Uma indicação de status informa se há mudanças não salvas, se uma opção está herdada, indisponível ou requer reinício do jogo.
6. Os nomes completos das versões de Proton permanecem acessíveis em listas estreitas; usar quebra de linha e tooltip como na correção atual do seletor de runtime.

## Modelo de dados proposto

Manter os campos atuais do registro do app e adicionar um objeto versionado para configurações futuras. Exemplo conceitual:

```json
{
  "windows_options_version": 1,
  "windows_options": {
    "runner": {
      "dxvk": null,
      "esync": null,
      "fsync": null,
      "fsr": null,
      "battlEyeRuntime": null,
      "easyAntiCheatRuntime": null,
      "dllOverrides": [],
      "debugLevel": null
    },
    "system": {
      "gpu": null,
      "mangoHud": null,
      "gamescope": null,
      "hdr": null,
      "resolution": null,
      "windowMode": null,
      "fpsLimit": null,
      "cpuLimit": null,
      "gameMode": null,
      "preferSystemLibraries": null,
      "environment": {}
    }
  }
}
```

`null` representa **herdar**. O esquema definitivo deve usar identificadores estáveis em `snake_case`, respeitar os nomes do JSON atual e evitar renomear campos antes de uma migração coberta por testes. O exemplo mostra a separação por grupo, não fixa a API interna.

## Regras e estados especiais

- **Wine selecionado:** esconder ou desabilitar opções Proton-only sem apagar seus valores salvos.
- **Gamescope desligado/indisponível:** desabilitar HDR, resolução, modo de janela e limite FPS; mostrar o motivo.
- **MangoHud/GameMode ausentes:** permitir salvar como preferência somente se o usuário entender que não terá efeito até a dependência estar disponível; o primeiro lançamento deve indicar a situação no status/log. Não falhar o jogo por causa de um overlay opcional.
- **GPU em detecção automática:** usar Auto se não for possível mapear a escolha a um mecanismo seguro e estável. Não inventar índices de GPU que mudem entre inicializações.
- **Anti-cheat:** descrever o que o interruptor ativa e exibir que suporte depende do jogo, do runtime e do serviço de anti-cheat. Não executar instaladores de anti-cheat.
- **Alteração de runtime:** conservar preferências dos dois runtimes; sinalizar que o jogo precisa ser fechado antes de mudar configuração efetiva.
- **Falha ao salvar:** manter formulário e alterações, reabilitar Save e apresentar erro próximo do status da tela.
- **Falha ao iniciar wrapper:** apontar a ferramenta ausente ou o comando rejeitado e oferecer voltar a Auto/desligado sem alterar outras preferências.

## Plano de implementação

### Fase 1 — Base de configuração e compatibilidade

1. Mapear campos atuais do registro e o fluxo `set_windows_launch_options`.
2. Definir identificadores, estados herdados, migração e regras de combinação dos dados por app e das preferências globais.
3. Preservar os campos antigos `disable_dxvk`, `disable_vkd3d`, `disable_esync`, `disable_fsync`, `launch_environment`, runtime, diretório, argumentos, game ID e prefixo isolado.
4. Criar testes de leitura de registros antigos, gravação sem perda de campos e conversão dos quatro controles Proton para a nova apresentação positiva.

### Fase 2 — Moldura da tela e Runner options

1. Implementar a janela/folha com abas, busca, Advanced, Cancel e Save.
2. Mover as opções atuais de runtime e inicialização para as abas correspondentes sem alterar seu resultado.
3. Reapresentar DXVK, esync e fsync como controles positivos quando fizer sentido, mantendo a compatibilidade dos dados legados.
4. Adicionar FSR, anti-cheat, DLL overrides e nível de diagnóstico somente após confirmar o mecanismo suportado no UMU/Proton usado pelo Packlift.
5. Adicionar testes de widget, validação, cancelamento, salvamento e preservação de configurações.

### Fase 3 — System options básicas

1. Implementar tabela de ambiente estruturada, GPU e limite de CPUs com estado Auto/Herdado.
2. Adicionar detecção de GameMode e MangoHud e integração opcional que não impeça a execução do jogo.
3. Implementar Gamescope com parâmetros tipados para resolução, janela e FPS.
4. Adicionar HDR experimental depois de validar pré-requisitos de compositor, Gamescope e sessão gráfica.
5. Testar com app nativo, build Flatpak com acesso ao host e sistemas sem cada ferramenta opcional.

### Fase 4 — Preferências globais, acessibilidade e lançamento

1. Adicionar preferências globais para MangoHud e GameMode, além de controles por app para voltar a herdar o valor global.
2. Revisar busca, navegação por teclado, nomes acessíveis, escala de texto e estados de dependência.
3. Registrar no log o perfil efetivo e as opções que foram ignoradas por indisponibilidade, sem incluir segredos de variáveis de ambiente.
4. Validar migração de dados, execução com Wine/GE-Proton, Flatpak/host, hardware híbrido e recursos externos presentes/ausentes.
5. Atualizar README e instruções de suporte com requisitos, limites de anti-cheat e opções avançadas.

## Testes e validação

- **Unidade:** parsing/validação das opções; resolução de herança; migração dos flags antigos; combinações incompatíveis; geração do vetor de argumentos; nenhum comando é interpretado como shell.
- **Registro:** editar uma opção não apaga runtime, game ID, argumentos, prefixo isolado, ambiente ou configurações desconhecidas.
- **GTK:** abas e busca filtram os controles corretos; Advanced altera visibilidade; Cancel descarta; Save mostra progresso e resultado; estado indisponível tem descrição acessível.
- **Integração Wine/Proton:** confirmar ambiente e argumentos finais com runner de teste, sem depender de jogos reais nem executar componentes de anti-cheat.
- **Recursos opcionais:** testar ferramenta encontrada, não encontrada, falha ao iniciar e cancelamento.
- **Ambiente:** testar Flatpak com host access ativo e inativo, múltiplas GPUs quando disponíveis, e session Wayland/X11.
- **Manual:** validar pelo menos um jogo DirectX 9/11, um DirectX 12, um jogo que precise de DLL override, um limite de FPS e uma situação de anti-cheat com aviso claro.

## Critérios de aceite

1. O usuário consegue abrir as opções de um app Windows da biblioteca e encontrar ajustes por nome sem percorrer todas as abas.
2. Save aplica todas as mudanças de uma vez; Cancel não modifica o registro.
3. Um app antigo mantém a runtime, prefixo, game ID, argumentos, diretório, variáveis e flags Proton depois de editar outro controle.
4. Wine não recebe opções Proton-only por engano, e trocar de runtime não apaga essas preferências.
5. Gamescope, MangoHud e GameMode não causam falha geral quando estiverem ausentes; o Packlift informa o que não pôde aplicar.
6. Nenhuma opção instala um pacote, runtime ou anti-cheat sem uma ação e autorização separadas do usuário.
7. Alterações por app não mudam outros apps. Campos herdados refletem o padrão global e podem ser restaurados.
8. Os controles são utilizáveis por teclado e leitor de tela, e a tela continua operável com janela estreita ou texto ampliado.
9. Os logs mostram o perfil de execução e os motivos de opções ignoradas, mas ocultam valores de variáveis marcadas como segredo.

## Decisões pendentes antes das fases 2 e 3

1. Confirmar a interface de opções do UMU/Proton para FSR, runtimes de BattlEye/EAC e nível de diagnóstico, por versão suportada.
2. Definir quais integrações opcionais serão suportadas dentro e fora do Flatpak, incluindo o método autorizado para chamar wrappers do host.
3. Decidir se a primeira versão inclui preferências globais editáveis ou se começa com valores padrão herdados fixos.
4. Confirmar se HDR, resolução e modo de janela devem ser apresentados apenas com Gamescope ou se haverá integração gráfica adicional.
5. Definir limites de validação de FPS e CPUs e o comportamento para valores removidos pelo hardware.

**Recomendação de entrega:** começar com as opções que o Packlift já grava, mais ambiente estruturado, DXVK/esync/fsync e debugging. Avançar para integrações externas somente após validar dependências, invocação segura e comportamento no Flatpak. Isso entrega valor cedo sem prometer compatibilidade que o runtime ainda não garante.
