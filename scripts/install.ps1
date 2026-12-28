# GitHub Releases の exe を取得・検証して Programs\mozu に入れる。
#   pwsh -NoProfile -File scripts\install.ps1              # 最新リリースを導入・更新
#   pwsh -NoProfile -File scripts\install.ps1 -Update      # 導入済みを更新（同じ版なら何もしない）
#   pwsh -NoProfile -File scripts\install.ps1 -CheckUpdate # 最新版があるかだけ確認
#   pwsh -NoProfile -File scripts\install.ps1 -FromSource  # ソースを検証・ビルドして bin\ に導入
#   pwsh -NoProfile -File scripts\install.ps1 -SkipCheck   # 確認を飛ばす
#   pwsh -NoProfile -File scripts\install.ps1 -InstallSpeech # speech.cpp がなければ、尋ねずに入れる
#   pwsh -NoProfile -File scripts\install.ps1 -SkipSpeech    # speech.cpp は入れない（尋ねない）
#   pwsh -NoProfile -File scripts\install.ps1 -Uninstall     # アプリ・PATH・自動起動を削除。設定・辞書・モデルは残す
#Requires -Version 7
param([switch]$SkipCheck, [switch]$InstallSpeech, [switch]$SkipSpeech, [switch]$NoStart,
    [switch]$Update, [switch]$CheckUpdate, [switch]$Force,
    [string]$Dir, [switch]$NoPath, [switch]$Uninstall, [switch]$FromSource,
    [string]$Version = 'latest', [string]$ReleaseDir)
$ErrorActionPreference = 'Stop'

$root = if ($PSScriptRoot) {
    if ((Split-Path $PSScriptRoot -Leaf) -eq 'scripts') { Split-Path $PSScriptRoot -Parent } else { $PSScriptRoot }
} else { $null }
$prebuilt = -not $FromSource
if ($FromSource -and ($ReleaseDir -or -not $root -or -not (Test-Path (Join-Path $root 'Cargo.toml')))) {
    throw '-FromSource は mozu のリポジトリで実行してください（-ReleaseDir と併用できません）'
}
if (-not $Dir) {
    $Dir = if ($prebuilt -and $root -and (Test-Path (Join-Path $root 'mozu.exe'))) { $root }
        elseif ($prebuilt) { Join-Path $env:LOCALAPPDATA 'Programs\mozu' }
        else { Join-Path $root 'bin' }
}
$bin = [IO.Path]::GetFullPath($Dir)
if ($bin -eq [IO.Path]::GetPathRoot($bin)) { throw 'ドライブ直下は指定できません' }
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$mozuDownloadState = [pscustomobject]@{ Path = $null }
$script:UpdateUpToDate = $false
$assets = [ordered]@{
    'mozu.exe' = 'mozu.exe'; 'mozu-tray.exe' = 'mozu-tray.exe'
    'README.md' = 'README.md'; 'LICENSE-MIT' = 'LICENSE-MIT'; 'LICENSE-APACHE' = 'LICENSE-APACHE'
    'THIRD-PARTY-NOTICES.md' = 'THIRD-PARTY-NOTICES.md'; 'DEPENDENCIES.txt' = 'DEPENDENCIES.txt'
    'readings.example.toml' = 'readings.example.toml'; 'vocabulary.example.toml' = 'vocabulary.example.toml'
    'install.ps1' = 'scripts/install.ps1'; 'setup-speech.ps1' = 'scripts/setup-speech.ps1'
}

# リリース情報を取得し、要求したタグと一致することを確かめる。
function Get-MozuRelease([string]$Tag) {
    $path = if ($Tag -eq 'latest') { 'latest' } else { "tags/$Tag" }
    $release = Invoke-RestMethod -UseBasicParsing -Headers @{
        'User-Agent' = 'mozu-install'; 'Accept' = 'application/vnd.github+json'
    } "https://api.github.com/repos/endo-ly/mozu/releases/$path"
    if ($release.draft -or ($Tag -ne 'latest' -and $release.tag_name -ne $Tag)) { throw '公開リリースを確認できません' }
    return $release
}

function Get-InstalledVersion {
    $exe = Join-Path $bin 'mozu.exe'
    if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { return $null }
    $output = & $exe --version 2>$null
    if ($LASTEXITCODE -ne 0) { return $null }
    [string]$line = $output | Select-Object -First 1
    if ([string]::IsNullOrWhiteSpace($line)) { return $null }
    if ($line -match '^mozu\s+(\S+)') { return $Matches[1] }
    return $null
}

function ConvertTo-VersionParts([string]$Text) {
    if ($Text -match '^v?(\d+)\.(\d+)\.(\d+)$') {
        return @([int]$Matches[1], [int]$Matches[2], [int]$Matches[3])
    }
    return $null
}

# 左が新しければ正、同じなら 0、右が新しければ負。
function Compare-VersionText([string]$Left, [string]$Right) {
    $a = ConvertTo-VersionParts $Left
    $b = ConvertTo-VersionParts $Right
    if ($a -and $b) {
        for ($i = 0; $i -lt 3; $i++) {
            if ($a[$i] -ne $b[$i]) { return [Math]::Sign($a[$i] - $b[$i]) }
        }
        return 0
    }
    return [string]::CompareOrdinal($Left.TrimStart('v'), $Right.TrimStart('v'))
}

function Test-VersionTag {
    if ($Version -ne 'latest' -and $Version -notmatch '^v[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?$') {
        throw '-Version は latest または v0.1.0 のようなタグにしてください'
    }
}

function Show-UpdateStatus {
    Test-VersionTag
    $release = Get-MozuRelease $Version
    $current = Get-InstalledVersion
    if (-not $current) {
        Write-Host "利用できる最新版: $($release.tag_name)（導入済みの mozu を確認できません）"
        return
    }
    $comparison = Compare-VersionText $release.tag_name "v$current"
    if ($comparison -gt 0) {
        Write-Host "新しいバージョンがあります: $($release.tag_name)（現在: v$current）"
    }
    elseif ($comparison -eq 0) {
        Write-Host "最新です: $($release.tag_name)"
    }
    else {
        Write-Host "公開されている最新版は $($release.tag_name) です（現在: v$current の方が新しい）"
    }
}

# 全ファイルを検証するまで、動いているアプリや導入先には触れない。
function Get-ReleaseFiles {
    if ($ReleaseDir) {
        $source = [IO.Path]::GetFullPath($ReleaseDir)
        if (-not (Test-Path -LiteralPath $source -PathType Container)) { throw "-ReleaseDir が見つかりません: $ReleaseDir" }
    }
    else {
        Test-VersionTag
        $release = Get-MozuRelease $Version
        if ($Update -and -not $Force) {
            $current = Get-InstalledVersion
            if ($current) {
                $comparison = Compare-VersionText $release.tag_name "v$current"
                if ($comparison -eq 0 -or ($Version -eq 'latest' -and $comparison -lt 0)) {
                    if ($comparison -eq 0) { Write-Host "最新です: $($release.tag_name)（現在: v$current）" }
                    else { Write-Host "公開されている最新版より新しい版です: v$current（最新の公開版: $($release.tag_name)）" }
                    $script:UpdateUpToDate = $true
                    return $null
                }
            }
        }
        $source = Join-Path ([IO.Path]::GetTempPath()) "mozu-release-$([guid]::NewGuid().ToString('N'))"
        $mozuDownloadState.Path = $source
        New-Item -ItemType Directory $source | Out-Null
        foreach ($name in @('SHA256SUMS') + @($assets.Keys)) {
            $releaseAssets = @($release.assets | Where-Object name -CEQ $name)
            if ($releaseAssets.Count -ne 1) { throw "リリースに $name がありません" }
            $uri = [Uri]$releaseAssets[0].browser_download_url
            if ($uri.Scheme -ne 'https' -or $uri.Host -ne 'github.com' -or
                -not $uri.AbsolutePath.StartsWith('/endo-ly/mozu/releases/download/', [StringComparison]::Ordinal)) {
                throw '取得先が mozu の GitHub リリースの HTTPS URL ではありません'
            }
            Invoke-WebRequest -UseBasicParsing $uri.AbsoluteUri -OutFile (Join-Path $source $name)
        }
        Write-Host "取得しました: $($release.tag_name)"
    }
    $checksums = @{}
    foreach ($line in Get-Content -LiteralPath (Join-Path $source 'SHA256SUMS')) {
        if ($line -notmatch '^([0-9a-fA-F]{64})  ([A-Za-z0-9_.-]+)$' -or $checksums.ContainsKey($Matches[2])) {
            throw 'SHA256SUMS の書式が不正です'
        }
        $checksums[$Matches[2]] = $Matches[1]
    }
    foreach ($name in $assets.Keys) {
        $actual = (Get-FileHash -LiteralPath (Join-Path $source $name) -Algorithm SHA256).Hash
        if (-not $checksums.ContainsKey($name) -or $actual -ne $checksums[$name]) { throw "チェックサムが一致しません: $name" }
    }
    return $source
}

# 終了コードが 0 以外でも止まらずに、成功したかどうかを返す
function Test-Command([scriptblock]$command) {
    $ErrorActionPreference = 'Continue'
    & $command *> $null
    return $LASTEXITCODE -eq 0
}

# インストール先の mozu-tray.exe が動いているか。ほかの場所の mozu-tray には触らない。
function Get-ResidentProcess([string]$exe) {
    $processName = [IO.Path]::GetFileNameWithoutExtension($exe)
    $target = [IO.Path]::GetFullPath($exe)
    return @(Get-Process $processName -ErrorAction SilentlyContinue | Where-Object {
        try { $_.Path -and ([IO.Path]::GetFullPath($_.Path) -ieq $target) } catch { $false }
    })
}

# 動いているものに終了の合図を送り、終わるのを待つ（トレイのアイコンを片付けさせるため）
function Stop-Resident([string]$exe) {
    $running = Get-ResidentProcess $exe
    if (-not $running) { return }
    $processName = [IO.Path]::GetFileNameWithoutExtension($exe)
    Write-Host "== 動いている $processName を終了します" -ForegroundColor Cyan
    try {
        $quit = [System.Threading.EventWaitHandle]::OpenExisting("Local\$processName-quit")
        $null = $quit.Set()
        $quit.Dispose()
    }
    catch [System.Threading.WaitHandleCannotBeOpenedException] {
        # 合図を受け取れないときは、下で強制終了する
    }
    try { $running | Wait-Process -Timeout 10 -ErrorAction Stop } catch { } # すでに終わっていてもよい
    $left = @(Get-ResidentProcess $exe | Where-Object { -not $_.HasExited })
    if ($left) {
        Write-Warning "$processName が終了しなかったので強制終了します"
        $left | Stop-Process -Force
        try { $left | Wait-Process -Timeout 5 -ErrorAction Stop } catch { } # すでに終わっていてもよい
    }
}

# エンジンの管理役（mozu server run / mozu server run llm）は mozu.exe そのものなので、動いていると置き換えられない。
# 終わらせるとエンジンも止まる。動いていたエンジンの名前を返す
function Stop-EngineHost([string]$exe) {
    $hosts = @(Get-CimInstance Win32_Process -Filter "Name = 'mozu.exe'" |
        Where-Object { $_.ExecutablePath -eq $exe -and $_.CommandLine -match '\bserver\s+run(\s+\w+)?\s*$' })
    foreach ($item in $hosts) {
        Stop-Process -Id $item.ProcessId -Force -ErrorAction SilentlyContinue
        try { Wait-Process -Id $item.ProcessId -Timeout 10 -ErrorAction Stop } catch { } # すでに終わっていてもよい
    }
    return @($hosts | ForEach-Object { if ($_.CommandLine -match '\bserver\s+run\s+(\w+)\s*$') { $Matches[1] } else { 'speech' } })
}

# 配布ファイルを置き換える。起動中の exe は改名してから新しいファイルを置き、終了後に片付ける。
function Install-File([string]$Source, [string]$Destination) {
    New-Item -ItemType Directory -Force (Split-Path $Destination -Parent) | Out-Null
    if (-not $Destination.EndsWith('.exe', [StringComparison]::OrdinalIgnoreCase)) {
        Copy-Item -LiteralPath $Source -Destination $Destination -Force
        return
    }
    $backup = $null
    if (Test-Path -LiteralPath $Destination -PathType Leaf) {
        $backup = "$Destination.old.$([guid]::NewGuid().ToString('N').Substring(0, 8))"
        Move-Item -LiteralPath $Destination -Destination $backup -Force
    }
    try {
        Copy-Item -LiteralPath $Source -Destination $Destination -Force
    }
    catch {
        if ($backup -and (Test-Path -LiteralPath $backup -PathType Leaf)) {
            Remove-Item -LiteralPath $Destination -Force -ErrorAction SilentlyContinue
            Move-Item -LiteralPath $backup -Destination $Destination -Force -ErrorAction SilentlyContinue
        }
        throw
    }
    if ($backup) { Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue }
}

# 起動中だった旧 exe の残骸を片付ける（現在動いているものは消せないので残る）。
function Remove-StaleBackups {
    if (-not (Test-Path -LiteralPath $bin -PathType Container)) { return }
    Get-ChildItem -LiteralPath $bin -File -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^mozu(?:-tray)?\.exe\.old\.[0-9a-f]{8}$' } |
        ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue }
}

function Test-PathEntry([string]$Entry, [string]$Directory) {
    if ([string]::IsNullOrWhiteSpace($Entry)) { return $false }
    try { $full = [IO.Path]::GetFullPath($Entry.Trim().Trim('"')) } catch { return $false }
    return $full.TrimEnd('\', '/') -ieq $Directory.TrimEnd('\', '/')
}

function Test-SameFilePath([string]$Entry, [string]$Expected) {
    if ([string]::IsNullOrWhiteSpace($Entry)) { return $false }
    try { $full = [IO.Path]::GetFullPath($Entry.Trim().Trim('"')) } catch { return $false }
    return $full -ieq [IO.Path]::GetFullPath($Expected)
}

Push-Location $(if ($FromSource) { $root } else { Get-Location })
try {
    if ($CheckUpdate) {
        Show-UpdateStatus
        return
    }
    if ($Uninstall) {
        if (-not (Test-Path -LiteralPath (Join-Path $bin 'mozu.exe'))) { throw 'mozu の導入フォルダを確認できません' }
        Stop-Resident (Join-Path $bin 'mozu-tray.exe')
        $null = Stop-EngineHost (Join-Path $bin 'mozu.exe')
        $entry = Get-ItemProperty -LiteralPath $runKey -Name mozu-tray -ErrorAction SilentlyContinue
        if ($entry -and (Test-SameFilePath ([string]$entry.'mozu-tray') (Join-Path $bin 'mozu-tray.exe'))) {
            Remove-ItemProperty -LiteralPath $runKey -Name mozu-tray
        }
        if (-not $NoPath) {
            $userPath = [string][Environment]::GetEnvironmentVariable('Path', 'User')
            $kept = @($userPath -split ';' | Where-Object { -not (Test-PathEntry $_ $bin) })
            [Environment]::SetEnvironmentVariable('Path', ($kept -join ';'), 'User')
        }
        foreach ($exe in 'mozu.exe', 'mozu-tray.exe') {
            Remove-Item -LiteralPath (Join-Path $bin $exe) -ErrorAction SilentlyContinue
        }
        Remove-StaleBackups
        Write-Host "アプリを削除しました。残った配布文書は $bin から手動で削除できます。設定・辞書・モデル・ログは残しています。"
        return
    }
    if (-not $prebuilt) {
        if (-not $SkipCheck) {
            cargo fmt --all --check
            if ($LASTEXITCODE -ne 0) { throw "整形確認に失敗しました（終了コード $LASTEXITCODE）" }
            cargo clippy --locked --workspace --all-targets -- -D warnings
            if ($LASTEXITCODE -ne 0) { throw "clippyに失敗しました（終了コード $LASTEXITCODE）" }
            cargo test --locked --workspace
            if ($LASTEXITCODE -ne 0) { throw "テストに失敗しました（終了コード $LASTEXITCODE）" }
        }
        Write-Host '== cargo build --release' -ForegroundColor Cyan
        cargo build --locked --release -p mozu-tray -p mozu-cli
        if ($LASTEXITCODE -ne 0) { throw "ビルドに失敗しました（終了コード $LASTEXITCODE）" }
    } else {
        $releaseSource = Get-ReleaseFiles
        if ($script:UpdateUpToDate) { return }
    }

    $trayWasRunning = @(Get-ResidentProcess (Join-Path $bin 'mozu-tray.exe')).Count -gt 0
    Stop-Resident (Join-Path $bin 'mozu-tray.exe')
    $runningEngines = @(Stop-EngineHost (Join-Path $bin 'mozu.exe'))

    New-Item -ItemType Directory -Force $bin | Out-Null
    Remove-StaleBackups
    if ($prebuilt) {
        foreach ($name in $assets.Keys) {
            Install-File (Join-Path $releaseSource $name) (Join-Path $bin $assets[$name])
        }
    } else {
        foreach ($name in $assets.Keys) {
            if ($name -eq 'DEPENDENCIES.txt') { continue }
            $source = switch ($name) {
                'mozu.exe' { Join-Path $root "target\release\$name" }
                'mozu-tray.exe' { Join-Path $root "target\release\$name" }
                'install.ps1' { Join-Path $PSScriptRoot $name }
                'setup-speech.ps1' { Join-Path $PSScriptRoot $name }
                default { Join-Path $root $name }
            }
            if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw "配布するファイルがありません: $source" }
            Install-File $source (Join-Path $bin $assets[$name])
        }
    }
    # mozu コマンドをどこからでも使えるよう、bin\ をユーザーの PATH に足す
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (-not $NoPath -and -not @($userPath -split ';' | Where-Object { Test-PathEntry $_ $bin }).Count) {
        [Environment]::SetEnvironmentVariable('Path', (([string]$userPath).TrimEnd(';') + ";$bin").TrimStart(';'), 'User')
        Write-Host "PATH に $bin を足しました（新しく開いたターミナルから mozu が使えます）"
    }
    $autostart = Get-ItemProperty -LiteralPath $runKey -Name mozu-tray -ErrorAction SilentlyContinue
    if ($autostart -and (Test-SameFilePath ([string]$autostart.'mozu-tray') (Join-Path $bin 'mozu-tray.exe'))) {
        Set-ItemProperty -LiteralPath $runKey -Name mozu-tray -Value ('"' + (Join-Path $bin 'mozu-tray.exe') + '"')
    }

    $mozu = Join-Path $bin 'mozu.exe'
    foreach ($engine in $runningEngines) {
        Write-Host "== $engine を起動し直します" -ForegroundColor Cyan
        if (-not (Test-Command { & $mozu server start $engine })) { Write-Warning "$engine を起動できません。mozu doctor で確かめてください" }
    }

    # speech.cpp が動いておらず、入ってもいなければ、入れるか尋ねる（更新時は尋ねない）
    $managed = $false
    if (-not $Update -and -not $SkipSpeech -and -not (Test-Command { & $mozu health } )) {
        # 置き場は mozu に聞く。mozu の出力は UTF-8
        $encoding = [Console]::OutputEncoding
        try {
            [Console]::OutputEncoding = [Text.Encoding]::UTF8
            $configPath = & $mozu config --path
        }
        finally { [Console]::OutputEncoding = $encoding }
        if (-not $configPath) { throw 'mozu の置き場を確認できません' }
        $hasSpeech = (Test-Path (Join-Path (Split-Path $configPath -Parent) 'speech\bin\speech.exe')) -or (Get-Command speech.exe -ErrorAction SilentlyContinue)
        $setup = if ($prebuilt) { Join-Path $bin 'scripts/setup-speech.ps1' } else { Join-Path $PSScriptRoot 'setup-speech.ps1' }
        if ($hasSpeech) {
            if ($InstallSpeech) {
                $choice = '1'
            }
            elseif ([Console]::IsInputRedirected) {
                $choice = '3'
            }
            else {
                Write-Host '既存の speech.exe が見つかりましたが、サーバーは起動していません。' -ForegroundColor Yellow
                Write-Host '  1: 既存の speech.exe を使ってモデルを選び、mozu から自動起動する'
                Write-Host '  2: mozu 用に最新の speech.cpp を別途導入してモデルを選ぶ'
                Write-Host '  3: 何もしない（自分で speech serve を起動して使う）'
                $choice = Read-Host '番号を選んでください [1/2/3]（既定: 3）'
            }
            if ($choice -eq '1') {
                & $setup -UseExisting -EnableManaged -NoRestart -Mozu $mozu
                $managed = $true
            }
            elseif ($choice -eq '2') {
                & $setup -Force -EnableManaged -NoRestart -Mozu $mozu
                $managed = $true
            }
            else {
                Write-Host 'speech.cpp は入っていますが、応答がありません。動かし方は README の「speech.cpp の管理モード」を見てください' -ForegroundColor Yellow
            }
        }
        else {
            $answer = if ($InstallSpeech) { 'y' }
            elseif ([Console]::IsInputRedirected) { 'n' }
            else { Read-Host 'speech.cpp（音声認識・合成のエンジン）を入れ、モデルを選びますか？ [Y/n]' }
            if ($answer -in '', 'y', 'Y') {
                & $setup -EnableManaged -NoRestart -Mozu $mozu
                $managed = $true
            }
            else {
                Write-Host "後で入れるときは: pwsh `"$setup`" -EnableManaged"
            }
        }
    }
    Write-Host "$(if ($Update) { '更新しました' } else { '導入しました' }): $bin"

    $startTray = -not $NoStart -and (-not $Update -or $trayWasRunning)
    if (-not $startTray) { return }
    Start-Process (Join-Path $bin 'mozu-tray.exe') -WorkingDirectory $bin -WindowStyle Hidden
    Write-Host "起動しました: $(Join-Path $bin 'mozu-tray.exe')" -ForegroundColor Green
    if ($Update) { return }

    # mozu-tray が speech.cpp を起動するときは、応答するまで待ってから診断する
    if ($managed) {
        Write-Host 'speech.cpp の起動を待っています…'
        for ($i = 0; $i -lt 60 -and -not (Test-Command { & $mozu health }); $i++) { Start-Sleep 1 }
    }
    Write-Host '== mozu doctor' -ForegroundColor Cyan
    # 診断の非ゼロ終了は表示するが、導入失敗にはしない。
    & { $ErrorActionPreference = 'Continue'; & $mozu doctor }
    if (-not (Get-ItemProperty $runKey -Name 'mozu-tray' -ErrorAction SilentlyContinue)) {
        Write-Host '初回は、タスクトレイのアイコンを右クリックして「ログオン時に起動」にチェックを入れてください'
    }
}
finally {
    if ($mozuDownloadState.Path) {
        $downloadPath = [IO.Path]::GetFullPath($mozuDownloadState.Path)
        $tempParent = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\', '/')
        if ((Split-Path $downloadPath -Parent) -eq $tempParent -and (Split-Path $downloadPath -Leaf) -match '^mozu-release-[0-9a-f]{32}$') {
            foreach ($name in @('SHA256SUMS') + @($assets.Keys)) {
                $file = Join-Path $downloadPath $name
                if (Test-Path -LiteralPath $file -PathType Leaf) { Remove-Item -LiteralPath $file }
            }
            if ((Test-Path -LiteralPath $downloadPath) -and -not @(Get-ChildItem -LiteralPath $downloadPath -Force).Count) {
                Remove-Item -LiteralPath $downloadPath
            }
        }
    }
    Pop-Location
}
