# DplyAgent — Build Script for Windows (PowerShell 5.1+)
$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $PSScriptRoot
$BuildJsonPath = Join-Path $RootDir "build.json"
$DistDir = Join-Path $RootDir "dist"
$AssetsDir = Join-Path $RootDir "assets"
$IconPngPath = Join-Path $AssetsDir "icon.png"
$IconIcoPath = Join-Path $AssetsDir "icon.ico"

function Ensure-AppIcon {
    if (-not (Test-Path $IconPngPath)) {
        throw "Icone da aplicacao nao encontrado em: $IconPngPath"
    }

    $needsIco = (-not (Test-Path $IconIcoPath)) -or
        ((Get-Item $IconPngPath).LastWriteTimeUtc -gt (Get-Item $IconIcoPath).LastWriteTimeUtc)

    if (-not $needsIco) {
        return
    }

    Write-Host "Gerando assets\icon.ico a partir de assets\icon.png..." -ForegroundColor Cyan
    Add-Type -AssemblyName System.Drawing
    $img = [System.Drawing.Image]::FromFile($IconPngPath)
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

        $fs = [System.IO.File]::Create($IconIcoPath)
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

function Get-NextBuildNumber {
    if (-not (Test-Path $BuildJsonPath)) {
        @{ build = 0; last_build_at = "dev" } | ConvertTo-Json | Set-Content -Path $BuildJsonPath -Encoding UTF8
    }
    $data = Get-Content -Path $BuildJsonPath -Raw | ConvertFrom-Json
    $next = [int]$data.build + 1
    $stamp = (Get-Date).ToString("yyyy-MM-dd_HH-mm-ss-fff")
    @{ build = $next; last_build_at = $stamp } | ConvertTo-Json | Set-Content -Path $BuildJsonPath -Encoding UTF8
    return $next
}

function Stop-RunningInstances {
    $procs = Get-Process | Where-Object { $_.ProcessName -match '^dply(_win)?(_b\d+)?$' }
    if ($procs) {
        Write-Host "Fechando $($procs.Count) instancia(s) aberta(s) do DplyAgent..." -ForegroundColor Yellow
        $procs | Stop-Process -Force
        Start-Sleep -Milliseconds 400
    }
}

function Invoke-Build {
    Push-Location $RootDir
    try {
        # Ensure target\release\dply.exe is not locked before compiling
        Stop-RunningInstances

        # Ensure assets\icon.png and assets\icon.ico are present and up to date
        Ensure-AppIcon

        $buildNum = Get-NextBuildNumber
        Write-Host "`n=== Iniciando Build #$buildNum (Windows release) ===" -ForegroundColor Cyan

        # Prefer GNU toolchain if MSVC link.exe is not available
        $useGnu = -not (Get-Command "link.exe" -ErrorAction SilentlyContinue)
        if ($useGnu) {
            & cargo +stable-x86_64-pc-windows-gnu build --release
        } else {
            & cargo build --release
        }

        if ($LASTEXITCODE -ne 0) {
            throw "Falha na compilacao (exit code $LASTEXITCODE)."
        }

        if (-not (Test-Path $DistDir)) {
            New-Item -ItemType Directory -Path $DistDir | Out-Null
        }

        $srcExe = Join-Path $RootDir "target\release\dply.exe"
        $outExe = Join-Path $DistDir "dply_win.exe"
        Copy-Item -Path $srcExe -Destination $outExe -Force

        # Mantem apenas uma versao do binario por SO em dist/ (remove versoes antigas)
        $oldBuilds = @(
            Get-ChildItem -Path $DistDir -Filter "dply_b*.exe" -ErrorAction SilentlyContinue
            Get-ChildItem -Path $DistDir -Filter "dply_win_b*.exe" -ErrorAction SilentlyContinue
            Get-Item -Path (Join-Path $DistDir "dply.exe") -ErrorAction SilentlyContinue
        )
        foreach ($old in $oldBuilds) {
            Remove-Item -Path $old.FullName -Force -ErrorAction SilentlyContinue
        }

        Write-Host "`nBuild #$buildNum concluido com sucesso!" -ForegroundColor Green
        Write-Host "Executavel: $outExe`n" -ForegroundColor White
        return $outExe
    } finally {
        Pop-Location
    }
}

while ($true) {
    $exePath = Invoke-Build

    while ($true) {
        $choice = (Read-Host "Escolha uma acao: [G] Gerar outro build | [E] Executar build (fecha instancias abertas) | [S] Sair").Trim().ToUpper()

        if ($choice -eq "G") {
            break
        } elseif ($choice -eq "E") {
            Stop-RunningInstances
            Write-Host "Executando $exePath ..." -ForegroundColor Cyan
            Start-Process -FilePath $exePath
        } elseif ($choice -eq "S") {
            Write-Host "Encerrado." -ForegroundColor Gray
            exit 0
        } else {
            Write-Host "Opcao invalida. Use G, E ou S." -ForegroundColor Yellow
        }
    }
}
