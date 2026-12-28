# DplyAgent — GitHub Release & release.json Manifest Publisher
# Gera dist\release.json com SHA-256 e tamanhos reais dos 3 binarios, envia os binarios primeiro
# e publica o release.json por ultimo (evitando condicao de corrida na auto-atualizacao).
param(
    [string]$Tag = "latest",
    [string]$Repo = "",
    [string]$Notes = "",
    [switch]$PushGitFirst
)

[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $PSScriptRoot
$DistDir = Join-Path $RootDir "dist"
$BuildJsonPath = Join-Path $RootDir "build.json"
$CargoTomlPath = Join-Path $RootDir "Cargo.toml"

Push-Location $RootDir
$token = $null
try {
    if ([string]::IsNullOrWhiteSpace($Repo)) {
        $remoteUrl = (git remote get-url origin 2>$null | Out-String).Trim()
        if ($remoteUrl -match 'github\.com[:/]([^/]+/[^/.]+?)(\.git)?$') {
            $Repo = $Matches[1]
        } else {
            throw "Nao foi possivel detectar o repositorio GitHub a partir do remote 'origin'. Passe -Repo 'owner/repo'."
        }
    }

    if ($PushGitFirst) {
        $branch = (git rev-parse --abbrev-ref HEAD).Trim()
        Write-Host "-> Enviando git push origin $branch..." -ForegroundColor Cyan
        git push origin $branch | Out-Host
        if ($LASTEXITCODE -ne 0) {
            throw "Falha no git push origin $branch (exit code $LASTEXITCODE)."
        }
    }

    $cargoText = Get-Content -Path $CargoTomlPath -Raw
    $pkgVersion = "0.1.0"
    if ($cargoText -match '(?m)^version\s*=\s*"([^"]+)"') {
        $pkgVersion = $Matches[1]
    }

    if (-not (Test-Path $BuildJsonPath)) {
        throw "build.json nao encontrado em '$BuildJsonPath'."
    }
    $buildData = Get-Content -Path $BuildJsonPath -Raw | ConvertFrom-Json
    $buildNum = [int]$buildData.build
    $publishedAt = [string]$buildData.last_build_at

    $winBin   = Join-Path $DistDir "dply_win.exe"
    $linuxBin = Join-Path $DistDir "dply_linux"
    $macBin   = Join-Path $DistDir "dply_macos"

    foreach ($reqFile in @($winBin, $linuxBin, $macBin)) {
        if (-not (Test-Path $reqFile) -or (Get-Item $reqFile).Length -eq 0) {
            throw "Binario obrigatorio ausente ou vazio para Release: '$reqFile'. Execute .\scripts\build-all.ps1 primeiro."
        }
    }

    $winItem   = Get-Item $winBin
    $linuxItem = Get-Item $linuxBin
    $macItem   = Get-Item $macBin

    $winHash   = (Get-FileHash $winBin   -Algorithm SHA256).Hash.ToLowerInvariant()
    $linuxHash = (Get-FileHash $linuxBin -Algorithm SHA256).Hash.ToLowerInvariant()
    $macHash   = (Get-FileHash $macBin   -Algorithm SHA256).Hash.ToLowerInvariant()

    $baseDownloadUrl = "https://github.com/$Repo/releases/download/$Tag"
    $summaryNotes = if (-not [string]::IsNullOrWhiteSpace($Notes)) {
        $Notes
    } else {
        "Build #$buildNum (v$pkgVersion)"
    }

    $manifestObj = [ordered]@{
        version      = $pkgVersion
        build        = $buildNum
        published_at = $publishedAt
        notes        = $summaryNotes
        platforms    = [ordered]@{
            "windows-x86_64" = [ordered]@{
                asset      = "dply_win.exe"
                url        = "$baseDownloadUrl/dply_win.exe"
                size_bytes = [int64]$winItem.Length
                sha256     = $winHash
            }
            "linux-x86_64" = [ordered]@{
                asset      = "dply_linux"
                url        = "$baseDownloadUrl/dply_linux"
                size_bytes = [int64]$linuxItem.Length
                sha256     = $linuxHash
            }
            "macos-x86_64" = [ordered]@{
                asset      = "dply_macos"
                url        = "$baseDownloadUrl/dply_macos"
                size_bytes = [int64]$macItem.Length
                sha256     = $macHash
            }
        }
    }

    $releaseJsonPath = Join-Path $DistDir "release.json"
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    $manifestJson = $manifestObj | ConvertTo-Json -Depth 6
    [System.IO.File]::WriteAllText($releaseJsonPath, "$manifestJson`n", $utf8NoBom)
    Write-Host "-> Manifesto gerado: $releaseJsonPath (Build #$buildNum)" -ForegroundColor Cyan

    # Obtem token do ambiente (CI) ou do Git Credential Manager em memoria (sem nunca imprimir)
    if (-not [string]::IsNullOrWhiteSpace($env:GH_TOKEN)) {
        $token = $env:GH_TOKEN.Trim()
    } elseif (-not [string]::IsNullOrWhiteSpace($env:GITHUB_TOKEN)) {
        $token = $env:GITHUB_TOKEN.Trim()
    } else {
        $credLines = "protocol=https`nhost=github.com`n`n" | git credential fill
        foreach ($line in $credLines) {
            if ($line -match '^password=(.+)$') {
                $token = $Matches[1].Trim()
                break
            }
        }
    }

    if ([string]::IsNullOrWhiteSpace($token)) {
        throw "Sessao GitHub nao encontrada. Autentique o Git Credential Manager ou defina GH_TOKEN."
    }

    $headers = @{
        "Authorization"        = "Bearer $token"
        "Accept"               = "application/vnd.github+json"
        "X-GitHub-Api-Version" = "2022-11-28"
        "User-Agent"           = "DplyAgent-Release-Publisher"
    }

    $commitSha = (git rev-parse HEAD).Trim()
    $bt = [char]96
    $releaseBody = @(
        "Build **#$buildNum** (v$pkgVersion) — binario unico por sistema operacional (GUI + CLI + Auto-Update integrados).",
        "",
        "### Downloads",
        "- **Windows (x64):** ${bt}dply_win.exe${bt} (SHA-256: ${bt}$winHash${bt})",
        "- **Linux (x64):** ${bt}dply_linux${bt} (SHA-256: ${bt}$linuxHash${bt})",
        "- **macOS (x64):** ${bt}dply_macos${bt} (SHA-256: ${bt}$macHash${bt})",
        "- **Manifesto Auto-Update:** ${bt}release.json${bt}"
    ) -join "`n"

    $rel = $null
    try {
        $rel = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/tags/$Tag" -Headers $headers -Method Get
    } catch {
        $rel = $null
    }

    $releasePayload = @{
        tag_name         = $Tag
        target_commitish = $commitSha
        name             = "DplyAgent (Latest - Build #$buildNum)"
        body             = $releaseBody
        draft            = $false
        prerelease       = $false
    }
    $payloadBytes = [System.Text.Encoding]::UTF8.GetBytes(($releasePayload | ConvertTo-Json -Depth 5))

    if ($rel) {
        Write-Host "-> Atualizando Release '$Tag' em '$Repo'..." -ForegroundColor Cyan
        $rel = Invoke-RestMethod `
            -Uri "https://api.github.com/repos/$Repo/releases/$($rel.id)" `
            -Headers $headers `
            -Method Patch `
            -ContentType "application/json; charset=utf-8" `
            -Body $payloadBytes
    } else {
        Write-Host "-> Criando Release '$Tag' em '$Repo'..." -ForegroundColor Cyan
        $rel = Invoke-RestMethod `
            -Uri "https://api.github.com/repos/$Repo/releases" `
            -Headers $headers `
            -Method Post `
            -ContentType "application/json; charset=utf-8" `
            -Body $payloadBytes
    }

    # Ordem critica: sobe os 3 binarios PRIMEIRO e o release.json POR ULTIMO!
    $uploadPlan = @(
        @{ Path = $winBin;          ContentType = "application/octet-stream" },
        @{ Path = $linuxBin;        ContentType = "application/octet-stream" },
        @{ Path = $macBin;          ContentType = "application/octet-stream" },
        @{ Path = $releaseJsonPath; ContentType = "application/json" }
    )

    foreach ($entry in $uploadPlan) {
        $filePath = $entry.Path
        $fileName = [System.IO.Path]::GetFileName($filePath)
        $existingAsset = $rel.assets | Where-Object { $_.name -eq $fileName } | Select-Object -First 1
        if ($existingAsset) {
            Invoke-RestMethod `
                -Uri "https://api.github.com/repos/$Repo/releases/assets/$($existingAsset.id)" `
                -Headers $headers `
                -Method Delete | Out-Null
        }

        $uploadUri = "https://uploads.github.com/repos/$Repo/releases/$($rel.id)/assets?name=$fileName"
        $sizeLabel = [math]::Round((Get-Item $filePath).Length / 1MB, 2)
        Write-Host "-> Enviando '$fileName' ($sizeLabel MB)..." -ForegroundColor Cyan
        $uploaded = Invoke-RestMethod `
            -Uri $uploadUri `
            -Headers $headers `
            -Method Post `
            -ContentType $entry.ContentType `
            -InFile $filePath
        Write-Host "   OK: $($uploaded.browser_download_url)" -ForegroundColor Green
    }

    Write-Host "`nRelease Build #$buildNum publicada com sucesso em: $($rel.html_url)" -ForegroundColor Green
} finally {
    $token = $null
    Pop-Location
}
