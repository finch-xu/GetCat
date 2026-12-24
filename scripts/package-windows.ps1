# Windows 打包：构建 release 二进制（getcat 与 getcat-cli），产出三份东西 ——
#
#   $OUT_DIR/GetCat-windows-$ARCH_LABEL.exe       免安装单文件（名字不能改：老版本的更新器按它匹配）
#   $OUT_DIR/GetCat-windows-$ARCH_LABEL.msi       per-user 安装包（WiX v6，装到 %LOCALAPPDATA%\Programs\GetCat，内含 getcat.exe 与 getcat-cli.exe）
#   $OUT_DIR/getcat-cli-windows-$ARCH_LABEL.zip   独立 CLI 压缩包（内含 getcat-cli.exe、LICENSE、THIRD-PARTY.md）
#
# 环境变量：
#   $env:OUT_DIR                    输出目录（默认 dist）
#   $env:ARCH_LABEL                 文件名里的架构后缀（默认 x64）
#   $env:SKIP_BUILD                 1 = 跳过 cargo build
#   $env:SKIP_MSI                   1 = 只出免安装 exe（本机没装 WiX 时的逃生口）
#   $env:WINDOWS_CERT_PFX_PATH      Optional PKCS#12 (.pfx) certificate path for Authenticode signing
#   $env:WINDOWS_CERT_PFX_PASSWORD  Optional password for WINDOWS_CERT_PFX_PATH
#   $env:WINDOWS_TIMESTAMP_URL      Optional RFC 3161 timestamp server URL (default: http://timestamp.digicert.com)
#   $env:SIGNTOOL_ARGS              Optional extra/custom signtool.exe arguments (e.g. cert store / HSM)
#
# When WINDOWS_CERT_PFX_PATH or SIGNTOOL_ARGS is configured, built .exe and .msi files are signed
# via signtool.exe (SHA-256 + RFC 3161 timestamp). When neither is set, signing is skipped cleanly.
# Checksums and minisign signatures are added centrally by the release.yml sign job.
#
# 应用内更新器按扩展名分派：.exe 走「重命名旧文件、放入新文件」，.msi 走「写 apply.cmd，
# 等应用退出后 msiexec /passive 再拉起」。装了 MSI 的用户靠安装目录里的 install-source.txt
# 被识别出来，从而下载 .msi 而不是裸 exe。
$ErrorActionPreference = 'Stop'

$outDir = if ($env:OUT_DIR) { $env:OUT_DIR } else { 'dist' }
$archLabel = if ($env:ARCH_LABEL) { $env:ARCH_LABEL } else { 'x64' }

# 文件名后缀与 WiX 的 -arch 取值恰好同名，但语义不同（一个是产物命名约定，一个是
# MSI 的 Platform 字段），这里显式映射并拦下未知值，避免拼错后静默出错架构的包
$wixArch = switch ($archLabel) {
    'x64'   { 'x64' }
    'arm64' { 'arm64' }
    default { throw "未知的 ARCH_LABEL：$archLabel（支持 x64 / arm64）" }
}

$repoRoot = Resolve-Path (Join-Path $PSScriptRoot '..')
Set-Location $repoRoot

if ($env:SKIP_BUILD -ne '1') {
    cargo build --release --locked -p getcat-app -p getcat-cli
    if ($LASTEXITCODE -ne 0) { throw "cargo build 失败（exit $LASTEXITCODE）" }
}

$binary = Join-Path $repoRoot 'target\release\getcat.exe'
$cliBinary = Join-Path $repoRoot 'target\release\getcat-cli.exe'
if (-not (Test-Path $binary)) { throw "找不到 $binary" }
if (-not (Test-Path $cliBinary)) { throw "找不到 $cliBinary" }

New-Item -ItemType Directory -Force -Path $outDir | Out-Null

# ---------------------------------------------------------------------------
# Optional Authenticode signing helper
# ---------------------------------------------------------------------------

function Resolve-SignTool {
    $cmd = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }

    $programFilesX86 = ${env:ProgramFiles(x86)}
    if (-not [string]::IsNullOrWhiteSpace($programFilesX86)) {
        $kitsRoot = Join-Path $programFilesX86 'Windows Kits\10\bin'
        if (Test-Path $kitsRoot) {
            $candidates = @(
                Get-ChildItem -Path $kitsRoot -Filter 'signtool.exe' -Recurse -ErrorAction SilentlyContinue |
                    Where-Object { $_.FullName -match '\\(x64|arm64)\\signtool\.exe$' } |
                    Sort-Object FullName -Descending
            )
            if ($candidates.Count -gt 0) {
                return $candidates[0].FullName
            }
        }
    }
    throw 'signtool.exe not found; install the Windows SDK or add signtool.exe to PATH'
}

function Split-SignToolArgs {
    param([string]$Raw)
    if ([string]::IsNullOrWhiteSpace($Raw)) { return @() }
    # Split whitespace-delimited arguments while preserving double-quoted tokens.
    $regexMatches = [regex]::Matches($Raw, '"([^"]*)"|\S+')
    $tokens = @()
    foreach ($m in $regexMatches) {
        if ($m.Groups[1].Success) {
            $tokens += $m.Groups[1].Value
        } else {
            $tokens += $m.Value
        }
    }
    return $tokens
}

function Sign-IfConfigured {
    param(
        [Parameter(Mandatory = $true)]
        [string]$FilePath
    )

    $pfxPath = $env:WINDOWS_CERT_PFX_PATH
    $extraArgsRaw = $env:SIGNTOOL_ARGS
    if ([string]::IsNullOrWhiteSpace($pfxPath) -and [string]::IsNullOrWhiteSpace($extraArgsRaw)) {
        Write-Host "Skipping Authenticode signing for $FilePath (WINDOWS_CERT_PFX_PATH and SIGNTOOL_ARGS are not set)"
        return
    }

    if (-not (Test-Path -LiteralPath $FilePath)) {
        throw "Cannot sign missing file: $FilePath"
    }

    $signtool = Resolve-SignTool
    $timestampUrl = if (-not [string]::IsNullOrWhiteSpace($env:WINDOWS_TIMESTAMP_URL)) {
        $env:WINDOWS_TIMESTAMP_URL
    } else {
        'http://timestamp.digicert.com'
    }

    $extraTokens = Split-SignToolArgs -Raw $extraArgsRaw
    if (-not [string]::IsNullOrWhiteSpace($pfxPath)) {
        if (-not (Test-Path -LiteralPath $pfxPath)) {
            throw "WINDOWS_CERT_PFX_PATH does not exist: $pfxPath"
        }
        $signArgs = @('sign', '/fd', 'SHA256', '/tr', $timestampUrl, '/td', 'SHA256', '/f', $pfxPath)
        if (-not [string]::IsNullOrWhiteSpace($env:WINDOWS_CERT_PFX_PASSWORD)) {
            $signArgs += @('/p', $env:WINDOWS_CERT_PFX_PASSWORD)
        }
        if ($extraTokens.Count -gt 0) {
            $signArgs += $extraTokens
        }
    } elseif ($extraTokens.Count -gt 0 -and $extraTokens[0] -ieq 'sign') {
        $signArgs = $extraTokens
    } else {
        $signArgs = @('sign', '/fd', 'SHA256', '/tr', $timestampUrl, '/td', 'SHA256') + $extraTokens
    }
    $signArgs += $FilePath

    & $signtool @signArgs
    if ($LASTEXITCODE -ne 0) {
        throw "signtool.exe failed for $FilePath (exit $LASTEXITCODE)"
    }
    Write-Host "Signed $FilePath"
}

# ---------------------------------------------------------------------------
# 免安装版
# ---------------------------------------------------------------------------

$portable = Join-Path $outDir "GetCat-windows-$archLabel.exe"
Copy-Item -LiteralPath $binary -Destination $portable -Force
Sign-IfConfigured -FilePath $portable
Write-Host "已生成 $portable"

$cliStage = Join-Path (Join-Path $repoRoot $outDir) 'cli-payload'
if (Test-Path $cliStage) { Remove-Item -LiteralPath $cliStage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $cliStage | Out-Null
$stagedCliExe = Join-Path $cliStage 'getcat-cli.exe'
Copy-Item -LiteralPath $cliBinary -Destination $stagedCliExe -Force
Sign-IfConfigured -FilePath $stagedCliExe
Copy-Item -LiteralPath (Join-Path $repoRoot 'LICENSE') -Destination (Join-Path $cliStage 'LICENSE') -Force
Copy-Item -LiteralPath (Join-Path $repoRoot 'THIRD-PARTY.md') -Destination (Join-Path $cliStage 'THIRD-PARTY.md') -Force
$cliZip = Join-Path $outDir "getcat-cli-windows-$archLabel.zip"
Compress-Archive -Path "$cliStage\*" -DestinationPath $cliZip -Force
Remove-Item -LiteralPath $cliStage -Recurse -Force
Write-Host "已生成 $cliZip"

if ($env:SKIP_MSI -eq '1') {
    Get-Item $portable | Format-List Name, Length
    return
}

# ---------------------------------------------------------------------------
# MSI
# ---------------------------------------------------------------------------

# 版本从 cargo metadata 拿，和 bundle-macos.sh 同源（都读 getcat-app 这个包）
$metaJson = cargo metadata --no-deps --format-version 1
if ($LASTEXITCODE -ne 0) { throw "cargo metadata 失败（exit $LASTEXITCODE）" }
$version = ($metaJson | ConvertFrom-Json).packages |
    Where-Object { $_.name -eq 'getcat-app' } |
    Select-Object -ExpandProperty version
if (-not $version) { throw 'cargo metadata 里找不到 getcat-app 的版本' }

# MSI 的 ProductVersion 只收 a.b.c[.d] 的纯数字，预发布后缀得剥掉。
# 副作用：0.3.2-rc.1 与 0.3.2 的 MSI 版本相同，rc 覆盖装正式版不会触发 MajorUpgrade。
# rc 只用于演练，可以接受；正式版之间的升级不受影响。
$msiVersion = ($version -split '-')[0]
Write-Host "MSI 版本：$msiVersion（包版本 $version）"

# 绝对路径，两个原因：WiX 的 Source 相对路径是相对 .wxs 所在目录解析的；
# 而 .NET 的 [System.IO.File] 用的是进程 CurrentDirectory，Set-Location 并不会同步它
$payloadDir = Join-Path (Join-Path $repoRoot $outDir) 'msi-payload'
if (Test-Path $payloadDir) { Remove-Item -LiteralPath $payloadDir -Recurse -Force }
New-Item -ItemType Directory -Force -Path $payloadDir | Out-Null

$stagedMsiExe = Join-Path $payloadDir 'getcat.exe'
$stagedMsiCliExe = Join-Path $payloadDir 'getcat-cli.exe'
Copy-Item -LiteralPath $binary -Destination $stagedMsiExe -Force
Copy-Item -LiteralPath $cliBinary -Destination $stagedMsiCliExe -Force
Sign-IfConfigured -FilePath $stagedMsiExe
Sign-IfConfigured -FilePath $stagedMsiCliExe
Copy-Item -LiteralPath (Join-Path $repoRoot 'LICENSE') -Destination (Join-Path $payloadDir 'LICENSE') -Force
Copy-Item -LiteralPath (Join-Path $repoRoot 'THIRD-PARTY.md') -Destination (Join-Path $payloadDir 'THIRD-PARTY.md') -Force

# 安装来源标记：免安装版没有这个文件，应用据此决定自动更新拉 .msi 还是裸 .exe。
# 写成不带 BOM 的 ASCII，Rust 端是 trim + 大小写不敏感比较。
[System.IO.File]::WriteAllText((Join-Path $payloadDir 'install-source.txt'), "msi`n")

$wxs = Join-Path $repoRoot 'crates\getcat-app\resources\windows\GetCat.wxs'
$icon = Join-Path $repoRoot 'crates\getcat-app\resources\windows\getcat.ico'
$licenseRtf = Join-Path $repoRoot 'crates\getcat-app\resources\windows\LICENSE.rtf'
$bannerBmp = Join-Path $repoRoot 'crates\getcat-app\resources\windows\wix-banner.bmp'
$dialogBmp = Join-Path $repoRoot 'crates\getcat-app\resources\windows\wix-dialog.bmp'
foreach ($required in @($wxs, $icon, $licenseRtf, $bannerBmp, $dialogBmp)) {
    if (-not (Test-Path $required)) { throw "找不到 $required" }
}

# dotnet tool install --global 装到 ~/.dotnet/tools，多数环境已在 PATH 里；没有就补上
if (-not (Get-Command wix -ErrorAction SilentlyContinue)) {
    $toolsDir = Join-Path $env:USERPROFILE '.dotnet\tools'
    if (Test-Path (Join-Path $toolsDir 'wix.exe')) {
        $env:PATH = "$toolsDir;$env:PATH"
    } else {
        throw '找不到 wix 命令。安装：dotnet tool install --global wix --version 6.*'
    }
}

$msi = Join-Path $outDir "GetCat-windows-$archLabel.msi"
wix build `
    -arch $wixArch `
    -ext WixToolset.Util.wixext `
    -ext WixToolset.UI.wixext `
    -d Version=$msiVersion `
    -d PayloadDir=$payloadDir `
    -d IconFile=$icon `
    -d LicenseRtf=$licenseRtf `
    -d BannerBmp=$bannerBmp `
    -d DialogBmp=$dialogBmp `
    -o $msi `
    $wxs
if ($LASTEXITCODE -ne 0) { throw "wix build 失败（exit $LASTEXITCODE）" }

Sign-IfConfigured -FilePath $msi
Write-Host "已生成 $msi"
Get-Item $portable, $msi | Format-List Name, Length
