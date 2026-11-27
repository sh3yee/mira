# 生成可分发的 zip：Mira-<version>-win64.zip
# 依赖已构建好的 target/release/mira.exe（CI 里先 cargo build --release）。
param(
    [string]$Version = ""
)

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
if (-not $Version) {
    # 读 workspace 的 [workspace.package] version；不依赖 cargo metadata 的 UTF-8 输出，
    # 这样在 Windows PowerShell 5.1 下也能跑。
    $toml = Get-Content -LiteralPath (Join-Path $root 'Cargo.toml') -Raw -Encoding UTF8
    if ($toml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        throw '无法从 Cargo.toml 读取版本号'
    }
}

$exe = Join-Path $root 'target\release\mira.exe'
if (-not (Test-Path -LiteralPath $exe)) { throw "找不到 $exe，请先 cargo build -p mira-app --release" }

$dist = Join-Path $root 'dist'
$stageName = "Mira-$Version-win64"
$stage = Join-Path $dist $stageName
$zip = Join-Path $dist "$stageName.zip"

if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
New-Item -ItemType Directory -Path $stage -Force | Out-Null

Copy-Item -LiteralPath $exe -Destination (Join-Path $stage 'Mira.exe')
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'install.cmd') -Destination $stage
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'uninstall.cmd') -Destination $stage

$readme = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'README.txt') -Raw -Encoding UTF8
$readme = $readme.Replace('{{VERSION}}', $Version)
Set-Content -LiteralPath (Join-Path $stage 'README.txt') -Value $readme -Encoding UTF8

if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -CompressionLevel Optimal

$hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLower()
$shaFile = "$zip.sha256"
Set-Content -LiteralPath $shaFile -Value "$hash  $stageName.zip" -Encoding ASCII

$size = [math]::Round((Get-Item -LiteralPath $zip).Length / 1MB, 2)
Write-Output "built $zip ($size MB)"
Write-Output "sha256 $hash"
Write-Output "exe version: $((Get-Item -LiteralPath $exe).VersionInfo.FileVersion)"
