# Instruções para agentes

## Testes automatizados são obrigatórios

- Para cada correção, melhoria ou alteração de comportamento, crie ou atualize testes automatizados que cubram o comportamento alterado.
- Para correções de bugs, inclua um teste de regressão que exercite o cenário que falhava. Quando possível, confirme que o teste falha antes da correção e passa depois.
- Mudanças de interface também devem ter testes de comportamento ou da estrutura dos widgets. Se precisarem de uma tela gráfica, execute-os no CI com Xvfb; não os remova só porque o ambiente local não tem display.
- Não encerre uma tarefa com testes falhando. Corrija a causa e rode novamente os testes afetados.
- Antes de concluir uma alteração de código, rode:

  ```sh
  cargo fmt --all -- --check
  cargo clippy --locked --all-targets --all-features -- -D warnings
  xvfb-run -a make test
  cargo test --locked --no-default-features
  ```

- Para testes que criam widgets GTK, use `xvfb-run -a` no CI. Se uma validação não puder ser executada localmente, registre o motivo e confirme que o CI a executa antes de integrar a mudança.
- Mantenha os testes no mesmo commit ou PR da alteração que eles protegem e inclua os resultados das validações no resumo final.

## Investigue antes de corrigir

- Antes de editar, confira `git status`, leia as instruções e os arquivos relacionados e pesquise todos os pontos de entrada e usos do comportamento (`rg`). Não sobrescreva mudanças locais do usuário.
- Trate prints e logs como evidências do problema: abra o arquivo completo quando houver anexo, localize a mensagem de erro e siga o fluxo de dados até a causa. Não conclua que corrigiu só porque a tela ou mensagem mudou.
- Para bugs, corrija a causa no ponto responsável e cubra o caminho real com um teste de regressão. Verifique também persistência, atalhos e outras telas que usam o mesmo dado.
- Mantenha a alteração dentro do pedido. Não misture refatorações ou mudanças de produto sem relação com ele.
- Ao retomar uma tarefa, confira o que já foi feito e o que falta antes de recomeçar; preserve decisões e resultados já confirmados.

## Verificação de interface

- Use a captura de tela para localizar o sintoma, depois inspecione o widget, os estilos e o estado de carregamento que o produzem. Valide também os estados vazio, erro e sucesso quando forem relevantes.
- Confira a janela em tamanhos diferentes e com conteúdo curto e longo. Evite áreas vazias grandes, cartões sem conteúdo, texto espremido ou cortado, controles fora da área visível e telas que param em carregamento após uma falha.
- Em carregamentos da loja, mantenha o estado de carregamento até a busca terminar; falhas temporárias devem ser tentadas novamente automaticamente com intervalo crescente, sem deixar a categoria num estado sem saída. A paginação “Mais” deve buscar resultados adicionais da categoria atual.
- Permissões Flatpak devem ser salvas automaticamente após cada alteração; não adicione um botão “Salvar” nesse fluxo.
- As operações de atualização/instalação devem mostrar etapa e tamanho quando disponíveis, inclusive para atualizações do sistema em distros atômicas. Se uma atualização exigir reinicialização, apresente a ação de reiniciar no lugar da ação de atualizar.

## Ícones e atalhos

- Antes de usar um ícone alternativo, investigue a fonte real do app. Para Flatpak, considere instalação de usuário e de sistema, exports do Flatpak, metadados e arquivos `.desktop`.
- Verifique separadamente o ícone na lista/detalhes do Packlift e o ícone do atalho no menu/área de trabalho. O atalho precisa apontar para o ícone correto, e alterações devem atualizar referências e caches relevantes; mudar apenas a imagem dentro do Packlift não resolve o menu do sistema.
- Não declare o problema resolvido até validar a origem usada pelo launcher e cobrir o caso com teste ou validação no CI. Se o app realmente não tiver ícone, respeite a estratégia de fallback já definida no projeto.

## Preferências de produto já confirmadas

- O Proton GE mais recente disponível é o padrão para novos apps/jogos Windows, salvo quando o usuário pedir outra coisa.
- O PRD `docs/PRD-windows-app-options.md` é a referência para planejar as opções de runner e sistema dos apps Windows; planejamento documentado não significa que as opções já estejam implementadas.
- Ao mexer em qualquer fluxo com essas preferências, confira a implementação existente e mantenha consistência com elas. Não apresente uma intenção ou um plano como funcionalidade concluída.

## Entrega em `main`

- Depois que as validações passarem, faça commit das alterações autorizadas e envie para `origin/main`. Não deixe o trabalho apenas no diretório local.
- Após o push, confirme que o GitHub Actions iniciou para o commit enviado e acompanhe o workflow até concluir; informe o resultado no resumo.
- Se o push for rejeitado por proteção da branch ou conflito, não force o push. Resolva a causa sem sobrescrever commits remotos ou explique claramente o bloqueio.
- Siga uma instrução explícita posterior do usuário para não publicar uma alteração específica.
