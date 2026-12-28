<p align="center">
  <img src="assets/icon.png" alt="DplyAgent" width="110" />
</p>

<h1 align="center">DplyAgent</h1>

<p align="center">
  <strong>Deploy rápido, seguro e com seu agente de IA no controle — sem nunca expor suas credenciais.</strong>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Rust-2024-orange?logo=rust&logoColor=white" alt="Rust" />
  <img src="https://img.shields.io/badge/Plataformas-Linux%20%7C%20Windows%20%7C%20macOS-blue" alt="Plataformas" />
  <img src="https://img.shields.io/badge/Licen%C3%A7a-MIT-green" alt="Licença MIT" />
  <img src="https://img.shields.io/badge/PRs-bem--vindos-brightgreen" alt="PRs bem-vindos" />
</p>

<p align="center">
  🇺🇸 <a href="README.md">English</a> &nbsp;|&nbsp; 🇧🇷 <strong>Português</strong>
</p>

<p align="center">
  <a href="#-o-problema-e-a-solução">Por quê?</a> •
  <a href="#-recursos">Recursos</a> •
  <a href="#-como-funciona-com-agentes-de-ia">Agentes de IA</a> •
  <a href="#-comandos-do-cli">Comandos</a> •
  <a href="#-download-e-compilação">Download & Compilação</a> •
  <a href="#-contribuições">Contribuições</a>
</p>

---

O **DplyAgent** é um binário único em Rust que combina uma **interface gráfica leve** e um **CLI completo** para fazer deploy e gerenciar aplicações em servidores VPS via SSH/SFTP — projetado desde o início para trabalhar em conjunto com agentes de IA **sem jamais expor senhas, chaves privadas ou tokens no chat ou nos logs**.

---

## 💡 O Problema e a Solução

Usar agentes de IA no terminal ou no editor acelerou drasticamente o desenvolvimento, mas na hora de colocar em produção surge um dilema: fazer todo o deploy manualmente ou correr o risco de expor credenciais de servidor no contexto da IA.

O **DplyAgent** resolve isso separando **quem guarda o segredo** de **quem executa a operação**:

```mermaid
flowchart LR
    User["👤 Você (GUI / Terminal)"] -->|Cadastra credenciais| Vault["🔐 Cofre Nativo do SO"]
    AI["🤖 Agente de IA (CLI)"] -->|"Usa apenas aliases<br/>(dply deploy, exec, logs)"| Bin["⚡ DplyAgent"]
    Vault -.->|Leitura segura em memória| Bin
    Bin -->|SSH / SFTP| VPS["🖥️ Servidor VPS"]
```

- **Você** cadastra servidores, credenciais e aplicações pela interface gráfica (ou terminal interativo). Os segredos ficam protegidos no **cofre nativo do sistema operacional**.
- **Seu agente de IA** opera o mesmo binário via CLI usando apenas *aliases* (`dply deploy minha-api`, `dply exec prod-1 -- ...`, `dply logs minha-api`), **sem jamais ter acesso às credenciais**.

---

## 🎯 Para quem é útil?

- **Desenvolvedores que usam agentes de IA** (Cursor, Claude Code, Codex, Antigravity, etc.) e querem delegar deploys, checagem de logs e manutenção de VPS com segurança.
- **Indie hackers, freelancers e times enxutos** que mantêm vários projetos em VPS e querem padronizar builds, hooks e uploads sem montar pipelines complexos.
- **Quem valoriza praticidade e leveza:** um único executável nativo (sem Electron, sem Node, sem OpenSSL externo) que atende tanto quem prefere clicar na GUI quanto quem automatiza tudo no terminal.

---

## ✨ Recursos

- **Binário único (GUI + CLI simultâneos):**
  - Abra o executável sem argumentos (ou rode `dply ui`) para usar a **interface gráfica** — cadastre servidores, aplicações e hooks, faça deploys com um clique, acompanhe logs, navegue e transfira arquivos via **SFTP**, descubra hosts na rede local e rode comandos rápidos.
  - Passe qualquer subcomando no terminal (`dply deploy`, `dply exec`, `dply logs`, etc.) para operar em **modo CLI headless**, ideal para agentes de IA e scripts.
  - Com **SQLite em modo WAL**, GUI e CLI funcionam ao mesmo tempo sem conflito.
- **Credenciais blindadas:**
  - Senhas e *passphrases* ficam exclusivamente no **cofre nativo do SO** (Windows Credential Manager, macOS Keychain, Linux Secret Service).
  - Nenhum comando de leitura ou arquivo de log jamais exibe credenciais.
- **Experiência AI-First:**
  - `dply --agent` entrega um manual compacto que ensina qualquer agente de IA a descobrir servidores/apps e operar o DplyAgent corretamente.
  - `dply prompt` (e os botões **"Copiar Prompt IA"** na GUI, nos níveis Geral, Servidor e Aplicação) gera um prompt pronto com o caminho exato do binário e os comandos prontos para colar no seu agente.
  - Saída estruturada (`--json`) para leitura confiável por IAs e automações.
- **Deploy inteligente com Git (`--scope`):**
  - `all`: envia todo o diretório local (ignorando `.git`).
  - `git-tracked`: envia apenas arquivos rastreados pelo Git — evita vazar `.env` ou itens do `.gitignore`.
  - `git-modified`: envia somente arquivos modificados ainda não commitados.
  - `git-commits --commits <id1,id2>`: envia apenas os arquivos alterados em commits específicos.
- **Pipeline completo com Hooks, Dry-Run e Histórico:**
  - Execute comandos antes e depois do envio, tanto localmente quanto no servidor remoto, simule o deploy com `--dry-run` e consulte execuções anteriores com `dply history`.
- **Operação completa da VPS:**
  - Execute comandos remotos (`dply exec`), acompanhe logs em tempo real (`dply logs -f`), abra sessões SSH interativas no terminal nativo (`dply ssh`) e gerencie arquivos via SFTP direto pela GUI.
- **Auditoria local automática:**
  - Toda ação do CLI/agente e resposta do servidor é registrada em `<dir_do_binario>/log/log.log` com rotação automática a cada **1 MB** e retenção dos últimos **5 arquivos** (sempre sem credenciais).

---

## 🤖 Como funciona com Agentes de IA

Depois de cadastrar seu servidor pela interface gráfica (ou pelo terminal), basta pedir ao seu agente de IA:

- *"Faz o deploy dessa aplicação usando o DplyAgent"*
- *"Verifica os últimos logs de produção no servidor `prod-1`"*
- *"Configura essa nova API no servidor `prod-1` usando o DplyAgent"*

O agente roda `dply --agent` (ou usa o prompt copiado pela GUI) e passa a operar de forma autônoma:
1. Descobre os servidores e aplicações configurados (`dply server list --json`, `dply app list --json`).
2. Executa `dply deploy`, `dply exec`, `dply logs` e `dply history` usando apenas os *aliases*.
3. Valida o resultado — tudo com rastreabilidade no log local e zero exposição de segredos.

---

## ⌨️ Comandos do CLI

> **Dica:** Os binários gerados em `dist/` se chamam `dply_linux`, `dply_macos` ou `dply_win.exe`. Nos exemplos abaixo usamos `dply` para simplificar — você pode renomear ou adicionar o binário ao seu `PATH`.

### Interface Gráfica e Guia para IA
```bash
dply                                            # Abre a interface gráfica (GUI)
dply ui                                         # Abre a interface gráfica explicitamente
dply --agent                                    # Imprime o manual estruturado para agentes de IA
dply prompt [--server <alias>] [--app <nome>]   # Gera prompt pronto para copiar no agente
dply export [backup.json]                       # Exporta servidores e aplicações para JSON (sem credenciais)
dply import <backup.json> [--overwrite]         # Importa servidores e aplicações de um arquivo JSON
```

### Servidores
```bash
dply server add <alias> --host <ip> --user <usuario> [--port 22] [--auth password|ssh-key|ssh-agent|none] [--key-path <caminho>]
dply server list [--json]                       # Lista servidores cadastrados (sem credenciais)
dply server edit <alias>                        # Edita host, porta, usuário ou credencial
dply server remove <alias>                      # Remove servidor e sua credencial do cofre
dply server test <alias>                        # Testa conectividade SSH
```

**Métodos de autenticação suportados (`--auth`):**
- `password`: senha salva no cofre nativo do SO.
- `ssh-key`: arquivo de chave privada (`id_ed25519`, `.pem`, etc.), com *passphrase* opcional no cofre do SO.
- `ssh-agent`: delega a autenticação ao agente SSH do sistema.
- `none`: conexão sem credencial cadastrada no DplyAgent.

### Aplicações
```bash
dply app add <nome> --server <alias> --local-path <dir_local> --remote-path <dir_remoto>
dply app list [--server <alias>] [--json]
dply app show <nome> [--json]                   # Exibe configuração e hooks da aplicação
dply app edit <nome>                            # Edita caminhos, servidor, logs e hooks
dply app remove <nome>                          # Remove aplicação
```

### Deploy, Logs, Histórico e Execução Remota
```bash
dply deploy <app> [--scope all|git-tracked|git-modified|git-commits] [--commits <h1,h2>] [--dry-run]
dply history <app> [--limit 20] [--json]        # Histórico de deploys da aplicação
dply logs <app> [-f|--follow]                   # Visualiza ou acompanha logs da aplicação
dply exec <server> -- <comando>                 # Executa comando remoto via SSH
dply ssh <server>                               # Abre sessão SSH no terminal nativo
```

### Hooks de Deploy
Cada aplicação suporta 4 etapas configuráveis:

| Etapa | Onde executa | Exemplo de uso |
| --- | --- | --- |
| `pre_deploy_local` | Máquina local | `npm run build`, `cargo build --release` |
| `pre_deploy_remote` | Servidor VPS | Backup da versão atual, parar serviço |
| `post_deploy_remote` | Servidor VPS | Migrations, `systemctl restart app`, `docker compose up -d` |
| `post_deploy_local` | Máquina local | Limpar temporários, enviar notificação |

---

## 🛠️ Stack Técnica

Construído 100% em **Rust** (edition 2024) para gerar um executável único, rápido e sem dependências de runtime:

- **CLI:** `clap`
- **GUI:** `eframe` / `egui`
- **SSH / SFTP:** `russh` + `russh-sftp` sobre `tokio`
- **Banco local:** `rusqlite` (SQLite embutido em modo WAL)
- **Cofre de credenciais:** `keyring` + `rpassword`

---

## 📦 Download e Compilação

### Baixar binário pronto
Você pode baixar a versão mais recente já compilada para **Linux (`dply_linux`)**, **macOS (`dply_macos`)** e **Windows (`dply_win.exe`)** na página de **[Releases](https://github.com/vagnervrds/DplyAgent/releases/latest)**.

### Compilando do código-fonte

**Pré-requisitos:** [Rust](https://www.rust-lang.org/tools/install) (toolchain atual com suporte a Rust 2024).

```bash
git clone https://github.com/vagnervrds/DplyAgent.git
cd DplyAgent
cargo build --release
```
O binário será gerado em `target/release/dply` (ou `target\release\dply.exe` no Windows).

### Build com os scripts auxiliares
O projeto inclui scripts prontos que compilam em modo release e geram o executável final em `dist/` (mantendo um único binário por sistema operacional):

- **Linux / macOS:**
  ```bash
  ./scripts/build.sh
  # Gera dist/dply_linux ou dist/dply_macos
  ```
- **Windows (PowerShell):**
  ```powershell
  .\scripts\build.ps1
  # Gera dist\dply_win.exe
  ```

---

## 🤝 Contribuições

Este é um projeto aberto e **qualquer tipo de contribuição é muito bem-vinda** — seja código, correção de bugs, ideias de novas funcionalidades, melhorias de interface/UX, documentação, traduções ou testes em diferentes ambientes.

Para contribuir:
1. Faça um **Fork** do repositório.
2. Crie uma branch para sua alteração (`git checkout -b feat/minha-melhoria`).
3. Faça suas mudanças e valide localmente (`cargo test` / `cargo build --release`).
4. Abra um **Pull Request** descrevendo o que foi alterado e o porquê.

Também fique à vontade para abrir uma *Issue* caso encontre algum problema ou queira discutir uma ideia antes de implementar.

---

## 📄 Licença

Distribuído sob a licença **[MIT](LICENSE)** — você pode usar, copiar, modificar, distribuir e incorporar este projeto livremente para **qualquer fim** (pessoal, educacional ou comercial).
