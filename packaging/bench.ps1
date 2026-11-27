[CmdletBinding()]
param(
    [int]$Runs = 3,
    [switch]$SkipBuild,
    [string]$Exe = ''
)

[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
if (-not $Exe) { $Exe = Join-Path $root 'target\release\mira.exe' }

$Budget20Ms = 300
$Budget50Ms = 1000
$BudgetMemMb = 120
$BudgetFps = 59.0
$BudgetP95Ms = 20.0
$BudgetExeMb = 10.0

if (-not $SkipBuild) {
    Write-Host '== 构建 release =='
    & cargo build -p mira-app --release
    if ($LASTEXITCODE -ne 0) { throw 'cargo build 失败' }
}
if (-not (Test-Path $Exe)) { throw "找不到 $Exe" }

$benchDir = Join-Path $root 'target\bench'
$img20 = Join-Path $benchDir '20mp\20mp.jpg'
$img50 = Join-Path $benchDir '50mp\50mp.jpg'
if (-not (Test-Path $img20) -or -not (Test-Path $img50)) {
    Write-Host '== 生成 20MP / 50MP 测试图 =='
    & cargo run -p mira-core --release --example gen_bench_images -- $benchDir
    if ($LASTEXITCODE -ne 0) { throw '生成测试图失败' }
}

function Invoke-MiraBench {
    param(
        [string]$Image,
        [string]$Mode
    )
    $tag = [guid]::NewGuid().ToString('N')
    $out = Join-Path $benchDir ("bench-$tag.out")
    $err = Join-Path $benchDir ("bench-$tag.err")
    $proc = Start-Process -FilePath $Exe -ArgumentList @($Mode, $Image) -RedirectStandardOutput $out -RedirectStandardError $err -PassThru
    try {
        $deadline = (Get-Date).AddSeconds(20)
        $line = $null
        while ((Get-Date) -lt $deadline) {
            Start-Sleep -Milliseconds 100
            if (Test-Path $out) {
                $line = Get-Content $out -ErrorAction SilentlyContinue | Where-Object { $_ -match '^MIRA_BENCH' } | Select-Object -Last 1
                if ($line) { break }
            }
            $proc.Refresh()
            if ($proc.HasExited) { break }
        }
        if (-not $line) {
            $detail = ''
            if (Test-Path $err) { $detail = (Get-Content $err -ErrorAction SilentlyContinue | Select-Object -Last 5) -join ' / ' }
            throw "Mira bench 没有输出（$Mode $Image）。$detail"
        }

        $result = [ordered]@{ Line = $line }
        if ($Mode -eq '--bench') {
            Start-Sleep -Milliseconds 1200
            $proc.Refresh()
            $result.WorkingSetMB = [math]::Round($proc.WorkingSet64 / 1MB, 1)
            if ($line -match 'first_frame_ms=([0-9.]+)') { $result.FirstFrameMs = [double]$matches[1] }
            if ($line -match 'window_ms=([0-9]+)') { $result.WindowMs = [double]$matches[1] }
            if ($line -match 'decode_ms=([0-9]+)') { $result.DecodeMs = [double]$matches[1] }
            if ($line -match 'texture_ms=([0-9]+)') { $result.TextureMs = [double]$matches[1] }
        } else {
            if ($line -match 'fps=([0-9.]+)') { $result.Fps = [double]$matches[1] }
            if ($line -match 'p95_ms=([0-9.]+)') { $result.P95Ms = [double]$matches[1] }
            if ($line -match 'frames=([0-9]+)') { $result.Frames = [int]$matches[1] }
        }
        return [pscustomobject]$result
    }
    finally {
        $proc.Refresh()
        if (-not $proc.HasExited) {
            Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
        }
        Remove-Item $out, $err -ErrorAction SilentlyContinue
    }
}

function Get-Median {
    param([double[]]$Values)
    $sorted = @($Values | Sort-Object)
    $count = $sorted.Count
    if ($count -eq 0) { return 0 }
    $mid = [int][math]::Floor($count / 2)
    if ($count % 2 -eq 1) { return [double]$sorted[$mid] }
    return ([double]$sorted[$mid - 1] + [double]$sorted[$mid]) / 2
}

# 上一次进程退出后 GPU/DWM 还没完全释放，紧接着测会偏高；预热一次再开始。
Write-Host '== 预热（丢弃）=='
$null = Invoke-MiraBench -Image $img20 -Mode '--bench'
$null = Invoke-MiraBench -Image $img50 -Mode '--bench'
Start-Sleep -Milliseconds 800

Write-Host ("== 首帧 / 内存（{0} 次取中位数，单图目录）==" -f $Runs)
$runs20 = @()
$runs50 = @()
for ($i = 1; $i -le $Runs; $i++) {
    $r20 = Invoke-MiraBench -Image $img20 -Mode '--bench'
    $runs20 += $r20
    Write-Host ("  20MP run {0}: {1}  ws={2}MB" -f $i, $r20.FirstFrameMs, $r20.WorkingSetMB)

    $r50 = Invoke-MiraBench -Image $img50 -Mode '--bench'
    $runs50 += $r50
    Write-Host ("  50MP run {0}: {1}  ws={2}MB" -f $i, $r50.FirstFrameMs, $r50.WorkingSetMB)
    Start-Sleep -Milliseconds 800
}

$first20 = Get-Median -Values ($runs20 | ForEach-Object { $_.FirstFrameMs })
$first50 = Get-Median -Values ($runs50 | ForEach-Object { $_.FirstFrameMs })
$window20 = Get-Median -Values ($runs20 | ForEach-Object { $_.WindowMs })
$mem20 = Get-Median -Values ($runs20 | ForEach-Object { $_.WorkingSetMB })
$mem50 = Get-Median -Values ($runs50 | ForEach-Object { $_.WorkingSetMB })
$decode20 = Get-Median -Values ($runs20 | ForEach-Object { $_.DecodeMs })
$decode50 = Get-Median -Values ($runs50 | ForEach-Object { $_.DecodeMs })

Write-Host '== 连续重绘（3 秒）=='
$fps20 = Invoke-MiraBench -Image $img20 -Mode '--bench-fps'
Write-Host ("  20MP: fps={0} p95={1}ms frames={2}" -f $fps20.Fps, $fps20.P95Ms, $fps20.Frames)

$exeMb = [math]::Round((Get-Item $Exe).Length / 1MB, 2)

$checks = @(
    [pscustomobject]@{ Name = '20MP 首帧'; Value = $first20; Unit = 'ms'; BudgetText = "< $Budget20Ms"; Pass = ($first20 -lt $Budget20Ms) },
    [pscustomobject]@{ Name = '50MP 首帧'; Value = $first50; Unit = 'ms'; BudgetText = "< $Budget50Ms"; Pass = ($first50 -lt $Budget50Ms) },
    [pscustomobject]@{ Name = '窗口创建'; Value = $window20; Unit = 'ms'; BudgetText = "< 首帧"; Pass = ($window20 -lt $first20) },
    [pscustomobject]@{ Name = '20MP 常驻内存'; Value = $mem20; Unit = 'MB'; BudgetText = "< $BudgetMemMb"; Pass = ($mem20 -lt $BudgetMemMb) },
    [pscustomobject]@{ Name = '缩放/平移'; Value = $fps20.Fps; Unit = 'fps'; BudgetText = ">= $BudgetFps"; Pass = ($fps20.Fps -ge $BudgetFps) },
    [pscustomobject]@{ Name = '帧时间 p95'; Value = $fps20.P95Ms; Unit = 'ms'; BudgetText = "< $BudgetP95Ms"; Pass = ($fps20.P95Ms -lt $BudgetP95Ms) },
    [pscustomobject]@{ Name = 'release exe'; Value = $exeMb; Unit = 'MB'; BudgetText = "< $BudgetExeMb"; Pass = ($exeMb -lt $BudgetExeMb) }
)

Write-Host ''
Write-Host '== 结果 =='
Write-Host ('{0,-16} {1,10} {2,-4} {3,12} {4}' -f '指标', '实测', '单位', '预算', '结果')
foreach ($check in $checks) {
    $mark = if ($check.Pass) { 'PASS' } else { 'FAIL' }
    Write-Host ('{0,-16} {1,10} {2,-4} {3,12} {4}' -f $check.Name, $check.Value, $check.Unit, $check.BudgetText, $mark)
}
Write-Host ''
Write-Host ("首帧拆解（中位数）：20MP decode={0}ms；50MP decode={1}ms；50MP 内存={2}MB" -f $decode20, $decode50, $mem50)
Write-Host ("产物：{0}（{1} MB）" -f $Exe, $exeMb)

$failed = $checks | Where-Object { -not $_.Pass }
if ($failed) {
    Write-Host ''
    Write-Host ('未达标：' + (($failed | ForEach-Object { $_.Name }) -join '、')) -ForegroundColor Red
    exit 1
}

Write-Host ''
Write-Host '全部达标。' -ForegroundColor Green
exit 0
