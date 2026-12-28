# Multi-Platform Build & Artifact Orchestrator powered by DplyAgent
# Mantem o DplyAgent 100% agnostico: le os alvos/servidores de deploy.local.json (ignorado no .gitignore),
# compila/coleta 1 ou mais arquivos de cada maquina via SSH/SFTP em staging, e somente ao finalizar todos
# os builds fecha eventual instancia Windows aberta para renomear e sobrescrever a versao antiga.
param(
    [string[]]$Targets = @("all"),
    [string]$ConfigPath = "",
    [switch]$SkipBuildBump,
    [switch]$PublishRelease,
    [switch]$Once
)

$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($ConfigPath)) {
    $ConfigPath = Join-Path $RootDir "deploy.local.json"
} elseif (-not [System.IO.Path]::IsPathRooted($ConfigPath)) {
    $ConfigPath = Join-Path $RootDir $ConfigPath
}

if (-not (Test-Path $ConfigPath)) {
    $examplePath = Join-Path $RootDir "deploy.local.example.json"
    throw "Arquivo de configuracao local nao encontrado em '$ConfigPath'. Copie '$examplePath' para '$ConfigPath' (ele ja esta no .gitignore) e preencha os aliases dos seus servidores cadastrados no DplyAgent."
}

$Config = Get-Content -Path $ConfigPath -Raw -Encoding UTF8 | ConvertFrom-Json
$ProjectName = if ($Config.project_name) { [string]$Config.project_name } else { "App" }
$DistRel = if ($Config.dist_dir) { [string]$Config.dist_dir } else { "dist" }
$DistDir = if ([System.IO.Path]::IsPathRooted($DistRel)) { $DistRel } else { Join-Path $RootDir $DistRel }

function Resolve-ProjectPath {
    param([string]$RelOrAbs)
    if ([string]::IsNullOrWhiteSpace($RelOrAbs)) {
        return $null
    }
    if ([System.IO.Path]::IsPathRooted($RelOrAbs)) {
        return $RelOrAbs
    }
    return Join-Path $RootDir ($RelOrAbs -replace '/', '\')
}

function Convert-ShellScriptsToLf {
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    $shFiles = Get-ChildItem -Path $PSScriptRoot -Filter "*.sh" -File -ErrorAction SilentlyContinue
    foreach ($file in $shFiles) {
        $raw = [System.IO.File]::ReadAllText($file.FullName, $utf8NoBom)
        if ($raw.Contains("`r`n")) {
            $lf = $raw.Replace("`r`n", "`n")
            [System.IO.File]::WriteAllText($file.FullName, $lf, $utf8NoBom)
        }
    }
}

function Ensure-WindowsIconIfConfigured {
    if (-not $Config.windows_icon -or -not $Config.windows_icon.png -or -not $Config.windows_icon.ico) {
        return
    }
    $iconPngPath = Resolve-ProjectPath ([string]$Config.windows_icon.png)
    $iconIcoPath = Resolve-ProjectPath ([string]$Config.windows_icon.ico)

    if (-not (Test-Path $iconPngPath)) {
        throw "Icone PNG configurado nao encontrado em: $iconPngPath"
    }

    $needsIco = (-not (Test-Path $iconIcoPath)) -or
        ((Get-Item $iconPngPath).LastWriteTimeUtc -gt (Get-Item $iconIcoPath).LastWriteTimeUtc)
    if (-not $needsIco) {
        return
    }

    Write-Host "Gerando icone Windows ($iconIcoPath)..." -ForegroundColor Cyan
    Add-Type -AssemblyName System.Drawing
    $img = [System.Drawing.Image]::FromFile($iconPngPath)
    try {
        $sizes = @(16, 32, 48, 64, 128, 256)
        $frames = @()
        foreach ($s in $sizes) {
            $b = New-Object System.Drawing.Bitmap($s, $s)
            $gr = [System.Drawing.Graphics]::FromImage($b)
            $gr.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
            $gr.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
            $gr.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
            $gr.DrawImage($img, 0, 0, $s, $s)
            $gr.Dispose()
            $ms = New-Object System.IO.MemoryStream
            $b.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
            $b.Dispose()
            $frames += ,@($s, $ms.ToArray())
            $ms.Dispose()
        }

        $fs = [System.IO.File]::Create($iconIcoPath)
        $bw = New-Object System.IO.BinaryWriter($fs)
        try {
            $bw.Write([uint16]0)
            $bw.Write([uint16]1)
            $bw.Write([uint16]$frames.Count)
            $offset = 6 + (16 * $frames.Count)
            foreach ($f in $frames) {
                $sz = [int]$f[0]
                $bytes = [byte[]]$f[1]
                $dim = if ($sz -ge 256) { [byte]0 } else { [byte]$sz }
                $bw.Write($dim)
                $bw.Write($dim)
                $bw.Write([byte]0)
                $bw.Write([byte]0)
                $bw.Write([uint16]1)
                $bw.Write([uint16]32)
                $bw.Write([uint32]$bytes.Length)
                $bw.Write([uint32]$offset)
                $offset += $bytes.Length
            }
            foreach ($f in $frames) {
                $bw.Write([byte[]]$f[1])
            }
        } finally {
            $bw.Dispose()
            $fs.Dispose()
        }
    } finally {
        $img.Dispose()
    }
}

function Update-SharedBuildMetadata {
    param([bool]$NoBump)
    if (-not $Config.build_metadata_file) {
        return $null
    }
    $buildJsonPath = Resolve-ProjectPath ([string]$Config.build_metadata_file)
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    if (-not (Test-Path $buildJsonPath)) {
        $initJson = "{`n  `"build`": 0,`n  `"last_build_at`": `"dev`"`n}`n"
        [System.IO.File]::WriteAllText($buildJsonPath, $initJson, $utf8NoBom)
    }

    $data = Get-Content -Path $buildJsonPath -Raw | ConvertFrom-Json
    if ($NoBump) {
        return [int]$data.build
    }

    $next = [int]$data.build + 1
    $stamp = (Get-Date).ToString("yyyy-MM-dd_HH-mm-ss-fff")
    $jsonOut = "{`n  `"build`": $next,`n  `"last_build_at`": `"$stamp`"`n}`n"
    [System.IO.File]::WriteAllText($buildJsonPath, $jsonOut, $utf8NoBom)
    return $next
}

function Test-FileLocked {
    param([string]$FilePath)
    if (-not (Test-Path $FilePath)) {
        return $false
    }
    try {
        $stream = [System.IO.File]::Open(
            $FilePath,
            [System.IO.FileMode]::Open,
            [System.IO.FileAccess]::ReadWrite,
            [System.IO.FileShare]::None
        )
        $stream.Close()
        $stream.Dispose()
        return $false
    } catch {
        return $true
    }
}

function Move-LockedExecutableAside {
    param([string]$ExePath)
    if (Test-FileLocked -FilePath $ExePath) {
        $aside = "$ExePath.running_$PID.old"
        if (Test-Path $aside) {
            Remove-Item -Path $aside -Force -ErrorAction SilentlyContinue
        }
        Write-Host "-> Binario em uso detectado ($ExePath). Renomeando em memoria sem fechar a aplicacao..." -ForegroundColor Yellow
        Move-Item -Path $ExePath -Destination $aside -Force
        return $aside
    }
    return $null
}

function Invoke-ConfiguredLocalBuildCommand {
    param([string]$BuildCmd)
    if ([string]::IsNullOrWhiteSpace($BuildCmd) -or $BuildCmd -eq "auto-cargo-release") {
        $useGnu = -not (Get-Command "link.exe" -ErrorAction SilentlyContinue)
        if ($useGnu) {
            & cargo +stable-x86_64-pc-windows-gnu build --release | Out-Host
        } else {
            & cargo build --release | Out-Host
        }
    } else {
        & cmd /c $BuildCmd | Out-Host
    }
    if ($LASTEXITCODE -ne 0) {
        throw "Falha na compilacao local (exit code $LASTEXITCODE)."
    }
}

function Get-IsolatedDplyRunner {
    $configuredCli = if ($Config.dply_cli_path) {
        Resolve-ProjectPath ([string]$Config.dply_cli_path)
    } else {
        $cmd = Get-Command "dply.exe" -ErrorAction SilentlyContinue
        if ($cmd) { $cmd.Source } else { Join-Path $RootDir "target\release\dply.exe" }
    }

    $needsBootstrap = -not (Test-Path $configuredCli)
    if (-not $needsBootstrap) {
        $helpText = (& $configuredCli pull --help 2>&1 | Out-String)
        if ($helpText -notmatch '--json') {
            $needsBootstrap = $true
        }
    }

    if ($needsBootstrap) {
        Write-Host "Preparando binario CLI do DplyAgent ($configuredCli)..." -ForegroundColor Cyan
        $null = Move-LockedExecutableAside -ExePath $configuredCli
        Invoke-ConfiguredLocalBuildCommand -BuildCmd "auto-cargo-release"
    }

    if (-not (Test-Path $configuredCli)) {
        throw "Binario do DplyAgent CLI nao encontrado em '$configuredCli'."
    }

    # Copia para %TEMP% para nunca travar target\release\dply.exe nem dist\dply_win.exe durante o deploy
    $runnerDir = Join-Path ([System.IO.Path]::GetTempPath()) "dply-runner-$PID"
    if (-not (Test-Path $runnerDir)) {
        New-Item -ItemType Directory -Path $runnerDir | Out-Null
    }
    $runnerExe = Join-Path $runnerDir "dply.exe"
    Copy-Item -Path $configuredCli -Destination $runnerExe -Force
    return $runnerExe
}

function Ensure-DplyRemoteApp {
    param(
        [string]$RunnerExe,
        [pscustomobject]$TargetCfg
    )

    $serverAlias = [string]$TargetCfg.server_alias
    $appName = [string]$TargetCfg.app_name
    $remotePath = [string]$TargetCfg.remote_path
    $preRemote = if ($TargetCfg.pre_deploy_remote) { [string]$TargetCfg.pre_deploy_remote } else { "mkdir -p $remotePath" }

    $serversRaw = (& $RunnerExe server list --json) | Out-String
    if ($LASTEXITCODE -ne 0) {
        throw "Falha ao consultar servidores no DplyAgent."
    }
    $servers = $serversRaw | ConvertFrom-Json
    $serverObj = $servers | Where-Object { $_.alias -eq $serverAlias } | Select-Object -First 1
    if (-not $serverObj) {
        throw "Servidor '$serverAlias' nao esta cadastrado no DplyAgent (verifique deploy.local.json ou cadastre pela GUI / 'dply server add')."
    }

    $appsRaw = (& $RunnerExe app list --json) | Out-String
    if ($LASTEXITCODE -ne 0) {
        throw "Falha ao consultar aplicacoes no DplyAgent."
    }
    $apps = $appsRaw | ConvertFrom-Json
    $existing = $apps | Where-Object { $_.name -eq $appName } | Select-Object -First 1

    if (-not $existing) {
        Write-Host "-> Registrando app '$appName' no servidor '$serverAlias'..." -ForegroundColor Cyan
        & $RunnerExe app add $appName `
            --server $serverAlias `
            --local-path $RootDir `
            --remote-path $remotePath `
            --pre-deploy-remote $preRemote | Out-Host
        if ($LASTEXITCODE -ne 0) {
            throw "Falha ao registrar app '$appName'."
        }
    } elseif (
        $existing.server_alias -ne $serverAlias -or
        $existing.local_path -ne $RootDir -or
        $existing.remote_path -ne $remotePath -or
        $existing.pre_deploy_remote -ne $preRemote
    ) {
        Write-Host "-> Atualizando configuracao do app '$appName' no DplyAgent..." -ForegroundColor Cyan
        & $RunnerExe app edit $appName `
            --server $serverAlias `
            --local-path $RootDir `
            --remote-path $remotePath `
            --pre-deploy-remote $preRemote | Out-Host
        if ($LASTEXITCODE -ne 0) {
            throw "Falha ao atualizar app '$appName'."
        }
    }
}

function Build-LocalTargetToStaging {
    param(
        [pscustomobject]$LocalCfg,
        [string]$StagingRoot,
        [AllowNull()][Nullable[int]]$BuildNum
    )

    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $label = if ($LocalCfg.label) { [string]$LocalCfg.label } else { "Windows" }
    $bTag = if ($null -ne $BuildNum) { "Build #$BuildNum" } else { "Build" }

    Write-Host "`n============================================================" -ForegroundColor Cyan
    Write-Host " [$label] Iniciando $bTag (compilacao local sem fechar app aberto)" -ForegroundColor Cyan
    Write-Host "============================================================" -ForegroundColor Cyan

    $asideFiles = @()
    foreach ($art in $LocalCfg.artifacts) {
        $srcPath = Resolve-ProjectPath ([string]$art.source)
        $moved = Move-LockedExecutableAside -ExePath $srcPath
        if ($moved) {
            $asideFiles += $moved
        }
    }

    Invoke-ConfiguredLocalBuildCommand -BuildCmd ([string]$LocalCfg.build_command)

    $targetStageDir = Join-Path $StagingRoot "local"
    New-Item -ItemType Directory -Path $targetStageDir -Force | Out-Null

    $stagedItems = @()
    $idx = 0
    foreach ($art in $LocalCfg.artifacts) {
        $idx++
        $srcPath = Resolve-ProjectPath ([string]$art.source)
        $finalPath = Resolve-ProjectPath ([string]$art.output)
        if (-not (Test-Path $srcPath)) {
            throw "Artefato local compilado nao encontrado em '$srcPath'."
        }
        $stageFile = Join-Path $targetStageDir ("{0}_{1}" -f $idx, [System.IO.Path]::GetFileName($finalPath))
        Copy-Item -Path $srcPath -Destination $stageFile -Force
        $stagedItems += [PSCustomObject]@{
            OS          = $label
            StagedPath  = $stageFile
            FinalPath   = $finalPath
            IsDirectory = (Get-Item $srcPath).PSIsContainer
            Seconds     = [math]::Round($sw.Elapsed.TotalSeconds, 1)
            AsidePaths  = $asideFiles
        }
    }

    $sw.Stop()
    foreach ($item in $stagedItems) {
        $item.Seconds = [math]::Round($sw.Elapsed.TotalSeconds, 1)
    }
    Write-Host "[$label] Compilado e preparado em staging em $([math]::Round($sw.Elapsed.TotalSeconds, 1))s." -ForegroundColor Green
    return $stagedItems
}

function Join-RemotePosixPath {
    param([string]$BasePath, [string]$RelOrAbs)
    $norm = $RelOrAbs -replace '\\', '/'
    if ($norm.StartsWith("/")) {
        return $norm
    }
    return "{0}/{1}" -f $BasePath.TrimEnd('/'), $norm.TrimStart('/')
}

function Build-RemoteTargetToStaging {
    param(
        [string]$RunnerExe,
        [pscustomobject]$TargetCfg,
        [string]$StagingRoot,
        [AllowNull()][Nullable[int]]$BuildNum
    )

    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $id = [string]$TargetCfg.id
    $label = if ($TargetCfg.label) { [string]$TargetCfg.label } else { $id }
    $serverAlias = [string]$TargetCfg.server_alias
    $appName = [string]$TargetCfg.app_name
    $remotePath = [string]$TargetCfg.remote_path
    $scope = if ($TargetCfg.deploy_scope) { [string]$TargetCfg.deploy_scope } else { "git-working" }
    $buildCmd = [string]$TargetCfg.build_command
    $bTag = if ($null -ne $BuildNum) { "Build #$BuildNum" } else { "Build" }

    Write-Host "`n============================================================" -ForegroundColor Cyan
    Write-Host " [$label] Iniciando $bTag via DplyAgent ('$serverAlias')" -ForegroundColor Cyan
    Write-Host "============================================================" -ForegroundColor Cyan

    Ensure-DplyRemoteApp -RunnerExe $RunnerExe -TargetCfg $TargetCfg

    Write-Host "-> Testando conexao SSH com '$serverAlias'..." -ForegroundColor Gray
    & $RunnerExe server test $serverAlias | Out-Host
    if ($LASTEXITCODE -ne 0) {
        throw "Falha de conexao SSH com '$serverAlias'."
    }

    Write-Host "-> Enviando arquivos do projeto via SFTP (--scope $scope)..." -ForegroundColor Gray
    & $RunnerExe deploy $appName --scope $scope | Out-Host
    if ($LASTEXITCODE -ne 0) {
        throw "Falha ao sincronizar arquivos para '$appName'."
    }

    if (-not [string]::IsNullOrWhiteSpace($buildCmd)) {
        Write-Host "-> Executando compilacao remota em '$serverAlias'..." -ForegroundColor Gray
        $cmdTokens = $buildCmd -split '\s+' | Where-Object { $_ -ne "" }
        & $RunnerExe exec $serverAlias -- @cmdTokens | Out-Host
        if ($LASTEXITCODE -ne 0) {
            throw "Falha na compilacao remota em '$serverAlias' ($label)."
        }
    }

    $targetStageDir = Join-Path $StagingRoot $id
    New-Item -ItemType Directory -Path $targetStageDir -Force | Out-Null

    $stagedItems = @()
    $idx = 0
    foreach ($art in $TargetCfg.artifacts) {
        $idx++
        if ($art.remotes) {
            # Lote multi-arquivos ou wildcards em uma unica sessao SFTP
            $remoteList = @()
            foreach ($r in $art.remotes) {
                $remoteList += (Join-RemotePosixPath -BasePath $remotePath -RelOrAbs ([string]$r))
            }
            $outDirStr = if ($art.output_dir) { [string]$art.output_dir } else { [string]$art.output }
            $finalDir = Resolve-ProjectPath $outDirStr
            $batchStageDir = Join-Path $targetStageDir "batch_$idx\"
            New-Item -ItemType Directory -Path $batchStageDir -Force | Out-Null

            Write-Host "-> Baixando lote SFTP ($($remoteList.Count) origem(ns)) de '$serverAlias'..." -ForegroundColor Gray
            $pullArgs = @("pull", $serverAlias) + $remoteList + @($batchStageDir)
            & $RunnerExe @pullArgs | Out-Host
            if ($LASTEXITCODE -ne 0) {
                throw "Falha no download SFTP em lote de '$serverAlias'."
            }

            $downloadedFiles = Get-ChildItem -Path $batchStageDir -Recurse -File
            foreach ($df in $downloadedFiles) {
                $relSub = $df.FullName.Substring($batchStageDir.TrimEnd('\').Length).TrimStart('\')
                $stagedItems += [PSCustomObject]@{
                    OS          = $label
                    StagedPath  = $df.FullName
                    FinalPath   = (Join-Path $finalDir $relSub)
                    IsDirectory = $false
                    Seconds     = 0
                    AsidePaths  = @()
                }
            }
        } else {
            $remoteSrc = Join-RemotePosixPath -BasePath $remotePath -RelOrAbs ([string]$art.remote)
            $finalOut = Resolve-ProjectPath ([string]$art.output)
            $looksLikeDirOrGlob = $remoteSrc.Contains("*") -or $remoteSrc.Contains("?") -or ([string]$art.output).EndsWith("/") -or ([string]$art.output).EndsWith("\")

            if ($looksLikeDirOrGlob) {
                $batchStageDir = Join-Path $targetStageDir "glob_$idx\"
                New-Item -ItemType Directory -Path $batchStageDir -Force | Out-Null
                Write-Host "-> Baixando artefatos SFTP ($remoteSrc) de '$serverAlias'..." -ForegroundColor Gray
                & $RunnerExe pull $serverAlias $remoteSrc $batchStageDir | Out-Host
                if ($LASTEXITCODE -ne 0) {
                    throw "Falha ao baixar '$remoteSrc' de '$serverAlias'."
                }
                $downloadedFiles = Get-ChildItem -Path $batchStageDir -Recurse -File
                foreach ($df in $downloadedFiles) {
                    $relSub = $df.FullName.Substring($batchStageDir.TrimEnd('\').Length).TrimStart('\')
                    $stagedItems += [PSCustomObject]@{
                        OS          = $label
                        StagedPath  = $df.FullName
                        FinalPath   = (Join-Path $finalOut $relSub)
                        IsDirectory = $false
                        Seconds     = 0
                        AsidePaths  = @()
                    }
                }
            } else {
                $stageFile = Join-Path $targetStageDir ("{0}_{1}" -f $idx, [System.IO.Path]::GetFileName($finalOut))
                Write-Host "-> Baixando binario via SFTP ($remoteSrc)..." -ForegroundColor Gray
                & $RunnerExe pull $serverAlias $remoteSrc $stageFile | Out-Host
                if ($LASTEXITCODE -ne 0) {
                    throw "Falha ao baixar '$remoteSrc' de '$serverAlias'."
                }
                if (-not (Test-Path $stageFile) -or (Get-Item $stageFile).Length -eq 0) {
                    throw "Arquivo baixado '$stageFile' esta ausente ou vazio."
                }
                $stagedItems += [PSCustomObject]@{
                    OS          = $label
                    StagedPath  = $stageFile
                    FinalPath   = $finalOut
                    IsDirectory = $false
                    Seconds     = 0
                    AsidePaths  = @()
                }
            }
        }
    }

    $sw.Stop()
    $elapsed = [math]::Round($sw.Elapsed.TotalSeconds, 1)
    foreach ($item in $stagedItems) {
        $item.Seconds = $elapsed
    }
    Write-Host "[$label] Concluido em ${elapsed}s ($($stagedItems.Count) artefato(s) em staging)." -ForegroundColor Green
    return $stagedItems
}

function Publish-AllStagedArtifacts {
    param(
        [array]$StagedItems,
        [pscustomobject]$LocalCfg
    )

    Write-Host "`n-> Finalizando deploy: publicando todos os binarios compilados em '$DistDir'..." -ForegroundColor Cyan

    # Verifica se existe instancia Windows em execucao SOMENTE agora no final
    $procPattern = if ($LocalCfg -and $LocalCfg.running_process_pattern) { [string]$LocalCfg.running_process_pattern } else { $null }
    $targetWinPaths = @($StagedItems | ForEach-Object { $_.FinalPath })

    $runningProcs = @()
    if ($procPattern) {
        $runningProcs += Get-Process | Where-Object {
            $_.Id -ne $PID -and $_.ProcessName -match $procPattern
        }
    }
    foreach ($p in (Get-Process | Where-Object { $_.Id -ne $PID })) {
        try {
            if ($p.Path -and ($targetWinPaths -contains $p.Path)) {
                $runningProcs += $p
            }
        } catch {
            # Processos de sistema sem permissao de leitura de Path
        }
    }
    $runningProcs = @($runningProcs | Sort-Object -Property Id -Unique)

    $wasRunningPath = $null
    if ($runningProcs.Count -gt 0) {
        try { $wasRunningPath = $runningProcs[0].Path } catch {}
        Write-Host "-> Fechando $($runningProcs.Count) instancia(s) Windows em execucao para renomear e sobrescrever a versao antiga..." -ForegroundColor Yellow
        $runningProcs | Stop-Process -Force -ErrorAction SilentlyContinue

        # Aguarda liberacao do lock de arquivo pelo Windows (ate 3s)
        for ($attempt = 0; $attempt -lt 20; $attempt++) {
            $stillLocked = $false
            foreach ($item in $StagedItems) {
                if ((Test-Path $item.FinalPath) -and (Test-FileLocked -FilePath $item.FinalPath)) {
                    $stillLocked = $true
                    break
                }
            }
            if (-not $stillLocked) { break }
            Start-Sleep -Milliseconds 150
        }
    }

    $published = @()
    foreach ($item in $StagedItems) {
        $destDir = Split-Path -Parent $item.FinalPath
        if (-not (Test-Path $destDir)) {
            New-Item -ItemType Directory -Path $destDir -Force | Out-Null
        }

        $tempTarget = "$($item.FinalPath).tmp_$PID"
        Copy-Item -Path $item.StagedPath -Destination $tempTarget -Force

        $oldBackup = "$($item.FinalPath).old_$PID"
        if (Test-Path $item.FinalPath) {
            if (Test-Path $oldBackup) {
                Remove-Item -Path $oldBackup -Force -ErrorAction SilentlyContinue
            }
            Move-Item -Path $item.FinalPath -Destination $oldBackup -Force
        }

        Move-Item -Path $tempTarget -Destination $item.FinalPath -Force

        if (Test-Path $oldBackup) {
            Remove-Item -Path $oldBackup -Force -ErrorAction SilentlyContinue
        }
        foreach ($aside in $item.AsidePaths) {
            if ($aside -and (Test-Path $aside)) {
                Remove-Item -Path $aside -Force -ErrorAction SilentlyContinue
            }
        }

        $fi = Get-Item -Path $item.FinalPath
        $hash = (Get-FileHash -Path $item.FinalPath -Algorithm SHA256).Hash.ToLowerInvariant()
        $published += [PSCustomObject]@{
            OS      = $item.OS
            Binary  = $item.FinalPath
            SizeMB  = [math]::Round($fi.Length / 1MB, 2)
            Seconds = $item.Seconds
            SHA256  = $hash
        }
    }

    # Limpa eventuais binarios .running_*.old antigos em target/release
    Get-ChildItem -Path (Join-Path $RootDir "target\release") -Filter "*.running_*.old" -ErrorAction SilentlyContinue |
        ForEach-Object { Remove-Item -Path $_.FullName -Force -ErrorAction SilentlyContinue }

    if ($runningProcs.Count -gt 0 -and $LocalCfg -and $LocalCfg.reopen_if_was_running) {
        $reopenExe = if ($wasRunningPath -and (Test-Path $wasRunningPath)) { $wasRunningPath } else { $published[0].Binary }
        if ($reopenExe -and (Test-Path $reopenExe)) {
            Write-Host "-> Reabrindo aplicacao atualizada ($reopenExe)..." -ForegroundColor Cyan
            Start-Process -FilePath $reopenExe
        }
    }

    return $published
}

function Test-TargetSelected {
    param([string]$TargetId, [string[]]$Requested)
    if ($Requested -contains "all") { return $true }
    foreach ($r in $Requested) {
        if ($r.Equals($TargetId, [System.StringComparison]::OrdinalIgnoreCase)) {
            return $true
        }
    }
    return $false
}

function Invoke-MultiPlatformPipeline {
    $totalSw = [System.Diagnostics.Stopwatch]::StartNew()
    $stagingRoot = Join-Path ([System.IO.Path]::GetTempPath()) "dply-build-staging-$PID"
    $runnerExe = $null

    Push-Location $RootDir
    try {
        Ensure-WindowsIconIfConfigured
        Convert-ShellScriptsToLf
        $buildNum = Update-SharedBuildMetadata -NoBump ([bool]$SkipBuildBump)
        $bHeader = if ($null -ne $buildNum) { "$ProjectName Build #$buildNum" } else { "$ProjectName Build" }

        Write-Host "`n############################################################" -ForegroundColor Magenta
        Write-Host " $bHeader — Config: $(Split-Path -Leaf $ConfigPath)" -ForegroundColor Magenta
        Write-Host "############################################################" -ForegroundColor Magenta

        if (Test-Path $stagingRoot) {
            Remove-Item -Path $stagingRoot -Recurse -Force
        }
        New-Item -ItemType Directory -Path $stagingRoot -Force | Out-Null

        $allStaged = @()

        # 1. Alvo local (ex.: Windows)
        if ($Config.local_target -and $Config.local_target.enabled) {
            $localId = if ($Config.local_target.id) { [string]$Config.local_target.id } else { "windows" }
            if (Test-TargetSelected -TargetId $localId -Requested $Targets) {
                $allStaged += Build-LocalTargetToStaging `
                    -LocalCfg $Config.local_target `
                    -StagingRoot $stagingRoot `
                    -BuildNum $buildNum
            }
        }

        # 2. Alvos remotos via DplyAgent SSH/SFTP (ex.: Linux, macOS, ou N servidores)
        $enabledRemoteTargets = @()
        if ($Config.remote_targets) {
            foreach ($rt in $Config.remote_targets) {
                if ($rt.enabled -and (Test-TargetSelected -TargetId ([string]$rt.id) -Requested $Targets)) {
                    $enabledRemoteTargets += $rt
                }
            }
        }

        if ($enabledRemoteTargets.Count -gt 0) {
            $runnerExe = Get-IsolatedDplyRunner
            foreach ($rt in $enabledRemoteTargets) {
                $allStaged += Build-RemoteTargetToStaging `
                    -RunnerExe $runnerExe `
                    -TargetCfg $rt `
                    -StagingRoot $stagingRoot `
                    -BuildNum $buildNum
            }
        }

        if ($allStaged.Count -eq 0) {
            throw "Nenhum alvo habilitado correspondeu ao filtro -Targets ($($Targets -join ', '))."
        }

        # 3. Somente apos TODOS os binarios estarem prontos em staging, fecha o app Windows (se estiver aberto) e sobrescreve
        $published = Publish-AllStagedArtifacts -StagedItems $allStaged -LocalCfg $Config.local_target
        $totalSw.Stop()

        Write-Host "`n==================== RESUMO ($bHeader) ====================" -ForegroundColor Green
        foreach ($r in $published) {
            Write-Host (" [{0,-7}] {1} ({2} MB | {3}s)" -f $r.OS, $r.Binary, $r.SizeMB, $r.Seconds) -ForegroundColor White
            Write-Host ("           sha256: {0}" -f $r.SHA256) -ForegroundColor DarkGray
        }
        Write-Host (" Tempo total: {0}s" -f [math]::Round($totalSw.Elapsed.TotalSeconds, 1)) -ForegroundColor Cyan
        Write-Host "================================================================`n" -ForegroundColor Green

        if ($PublishRelease) {
            $publishScript = Join-Path $PSScriptRoot "publish-release.ps1"
            if (-not (Test-Path $publishScript)) {
                throw "Script de publicacao nao encontrado em '$publishScript'."
            }
            & $publishScript | Out-Host
        }

        return $published
    } finally {
        if (Test-Path $stagingRoot) {
            Remove-Item -Path $stagingRoot -Recurse -Force -ErrorAction SilentlyContinue
        }
        if ($runnerExe) {
            $runnerDir = Split-Path -Parent $runnerExe
            if (Test-Path $runnerDir) {
                Remove-Item -Path $runnerDir -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
        Pop-Location
    }
}

$nonInteractive = $Once -or [Console]::IsInputRedirected -or (-not [Environment]::UserInteractive)

while ($true) {
    $publishedResults = Invoke-MultiPlatformPipeline

    if ($nonInteractive) {
        exit 0
    }

    $localExe = $null
    if ($Config.local_target -and $Config.local_target.artifacts -and $Config.local_target.artifacts.Count -gt 0) {
        $localExe = Resolve-ProjectPath ([string]$Config.local_target.artifacts[0].output)
    }

    while ($true) {
        $choice = (Read-Host "Escolha uma acao: [G] Gerar outro build | [E] Executar binario local | [P] Publicar Release no GitHub | [S] Sair").Trim().ToUpper()

        if ($choice -eq "G") {
            break
        } elseif ($choice -eq "E") {
            if ($localExe -and (Test-Path $localExe)) {
                Write-Host "Executando $localExe ..." -ForegroundColor Cyan
                Start-Process -FilePath $localExe
            } else {
                Write-Host "Executavel local nao encontrado." -ForegroundColor Yellow
            }
        } elseif ($choice -eq "P") {
            $publishScript = Join-Path $PSScriptRoot "publish-release.ps1"
            & $publishScript | Out-Host
        } elseif ($choice -eq "S") {
            Write-Host "Encerrado." -ForegroundColor Gray
            exit 0
        } else {
            Write-Host "Opcao invalida. Use G, E, P ou S." -ForegroundColor Yellow
        }
    }
}
