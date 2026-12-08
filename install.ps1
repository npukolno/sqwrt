# Installs sqwrt on Windows from its GitHub releases:
#
#   irm https://raw.githubusercontent.com/npukolno/sqwrt/sqwrt/install.ps1 | iex
#
# $env:SQWRT_VERSION = 'v0.8.0' installs that release instead of the latest,
# and $env:SQWRT_INSTALL_DIR another folder than %LOCALAPPDATA%\Programs\sqwrt.
# Running it again replaces the sqwrt that is there.
#
# $env:SQWRT_DOWNLOAD_URL names a folder that holds the archives in place of
# the release's, for mirrors and for testing this script.

# A script block, so that nothing it sets stays behind in the session that
# runs it through iex, and a failure stops it without closing the window.
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    Set-StrictMode -Version 2

    $repo = 'https://github.com/npukolno/sqwrt'

    function Say([string] $text) { Write-Host "sqwrt: $text" }

    # Windows PowerShell 5.1 may not offer TLS 1.2 on its own.
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
    switch ($arch) {
        'AMD64' { }
        # Windows 11 on Arm runs x64 programs.
        'ARM64' { Say 'there is no Arm build yet; installing the x64 one, which Windows on Arm runs' }
        default { throw "sqwrt: there is no sqwrt build for $arch Windows; build it from source: cargo install --git $repo sqwrt-cli --locked" }
    }
    $target = 'x86_64-pc-windows-msvc'
    $asset = "sqwrt-$target.zip"

    $version = if ($env:SQWRT_VERSION) { $env:SQWRT_VERSION } else { 'latest' }
    if ($version -eq 'latest') {
        $base = "$repo/releases/latest/download"
    } else {
        if (-not $version.StartsWith('v')) { $version = "v$version" }
        $base = "$repo/releases/download/$version"
    }
    if ($env:SQWRT_DOWNLOAD_URL) { $base = $env:SQWRT_DOWNLOAD_URL.TrimEnd('/') }
    $dir = if ($env:SQWRT_INSTALL_DIR) { $env:SQWRT_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\sqwrt' }

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("sqwrt-" + [Guid]::NewGuid())
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        Say "downloading $asset ($version)"
        $zip = Join-Path $tmp $asset
        foreach ($name in $asset, "$asset.sha256") {
            try {
                Invoke-WebRequest -UseBasicParsing -Uri "$base/$name" -OutFile (Join-Path $tmp $name)
            } catch {
                throw "sqwrt: could not download $base/${name}: $($_.Exception.Message)"
            }
        }

        $want = ((Get-Content -Raw (Join-Path $tmp "$asset.sha256")).Trim() -split '\s+')[0]
        $got = (Get-FileHash -Algorithm SHA256 $zip).Hash
        if (-not $want -or $got -ne $want) {
            throw "sqwrt: $asset does not match its checksum (expected $want, got $got); nothing was installed"
        }

        Expand-Archive -Path $zip -DestinationPath $tmp -Force
        $exe = Join-Path $tmp "sqwrt-$target\sqwrt.exe"
        if (-not (Test-Path $exe)) { throw "sqwrt: $asset has no sqwrt.exe in it" }

        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        $installed = Join-Path $dir 'sqwrt.exe'
        $old = Join-Path $dir 'sqwrt.exe.old'
        # A running sqwrt.exe cannot be overwritten, but it can be renamed:
        # the old one steps aside and goes the next time this runs.
        Remove-Item -Force -ErrorAction SilentlyContinue $old
        if (Test-Path $installed) { Move-Item -Force $installed $old }
        try {
            Copy-Item $exe $installed
        } catch {
            if (Test-Path $old) { Move-Item -Force $old $installed }
            throw
        }
        Remove-Item -Force -ErrorAction SilentlyContinue $old
        foreach ($doc in 'README.md', 'LICENSE-MIT', 'LICENSE-APACHE') {
            Copy-Item -Force (Join-Path $tmp "sqwrt-$target\$doc") $dir -ErrorAction SilentlyContinue
        }
    } finally {
        Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $tmp
    }

    $shown = (& $installed --version 2>$null)
    if (-not $shown) { $shown = 'sqwrt' }
    Say "installed $shown to $installed"

    # The user's Path, read and written as the registry keeps it, so that
    # entries such as %USERPROFILE%\bin stay unexpanded.
    $same = { param($a, $b) $a.Trim().TrimEnd('\') -eq $b.Trim().TrimEnd('\') }
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
    try {
        $path = [string] $key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        $entries = @($path -split ';' | Where-Object { $_ })
        $expanded = $entries | ForEach-Object { [Environment]::ExpandEnvironmentVariables($_) }
        if (-not ($expanded | Where-Object { & $same $_ $dir })) {
            $key.SetValue('Path', (@($entries) + $dir) -join ';', [Microsoft.Win32.RegistryValueKind]::ExpandString)
            # Setting a variable through .NET tells running programs, such
            # as Explorer, that the environment changed.
            [Environment]::SetEnvironmentVariable('SQWRT_INSTALLED', '1', 'User')
            [Environment]::SetEnvironmentVariable('SQWRT_INSTALLED', $null, 'User')
            Say "added $dir to your Path"
        }
    } finally {
        $key.Close()
    }
    if (-not ($env:Path -split ';' | Where-Object { $_ -and (& $same $_ $dir) })) {
        $env:Path = "$env:Path;$dir"
    }
    Say 'run sqwrt to start; terminals opened before this one need to be opened again to find it'
}
