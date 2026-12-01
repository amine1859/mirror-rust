$ErrorActionPreference = 'Stop'
$version = '5.0.1'
$expected = 'b12a2c4ee8be317422451fc7dcf8ee20a71b5ea7ef9ad73ddd825a25316227a5'
$root = Split-Path -Parent $PSScriptRoot
$temp = Join-Path ([IO.Path]::GetTempPath()) ('mirror-rust-scrcpy-' + [guid]::NewGuid())
New-Item -ItemType Directory -Path $temp | Out-Null
try {
    $zip = Join-Path $temp 'scrcpy.zip'
    Invoke-WebRequest "https://github.com/Genymobile/scrcpy/releases/download/v$version/scrcpy-win64-v$version.zip" -OutFile $zip
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash -ne $expected) { throw 'scrcpy archive checksum mismatch' }
    Expand-Archive -LiteralPath $zip -DestinationPath $temp
    $resources = Join-Path $root 'src-tauri/resources'
    New-Item -ItemType Directory -Force -Path $resources | Out-Null
    Copy-Item -Path (Join-Path $temp "scrcpy-win64-v$version/*") -Destination $resources -Force
    Write-Host "Prepared verified scrcpy $version in $resources"
} finally {
    Remove-Item -LiteralPath $temp -Recurse -Force
}
