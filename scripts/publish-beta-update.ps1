$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$root = Split-Path -Parent $PSScriptRoot
$config = Get-Content -Raw -LiteralPath (Join-Path $root 'src-tauri/tauri.conf.json') | ConvertFrom-Json
$version = $config.version
if ($version -notmatch '^\d+\.\d+\.\d+-beta\.\d+$') { throw "Expected a numbered beta version, got $version" }
$tag = "v$version"
$repo = 'amine1859/mirror-rust'
$channel = 'beta-updates'
$filename = "Continuum_${version}_x64-setup.exe"
$installer = Join-Path $root "src-tauri/target/release/bundle/nsis/$filename"
$signature = "$installer.sig"

$release = gh api "repos/$repo/releases/tags/$tag" | ConvertFrom-Json
if ($release.draft -or !$release.prerelease) { throw "$tag must be a published prerelease" }
foreach ($path in @($installer, $signature)) {
    $name = Split-Path -Leaf $path
    $asset = $release.assets | Where-Object name -eq $name
    $digest = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($asset.digest -ne "sha256:$digest") { throw "GitHub asset does not match local file $name" }
}

$temp = Join-Path ([IO.Path]::GetTempPath()) ('continuum-feed-' + [guid]::NewGuid())
New-Item -ItemType Directory -Path $temp | Out-Null
try {
    $feed = Join-Path $temp 'latest.json'
    $channels = gh api --paginate "repos/$repo/releases" --jq '.[].tag_name'
    if ($channel -in $channels) {
        gh release download $channel --repo $repo --pattern latest.json --dir $temp
        $previous = Get-Content -Raw -LiteralPath $feed | ConvertFrom-Json
        if ([semver]$previous.version -gt [semver]$version) {
            throw "The beta channel already points to a newer version ($($previous.version))."
        }
    }
    @{
        version = $version
        platforms = @{
            'windows-x86_64' = @{
                url = "https://github.com/$repo/releases/download/$tag/$filename"
                signature = (Get-Content -Raw -LiteralPath $signature).Trim()
            }
        }
    } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $feed -Encoding utf8NoBOM

    if ($channel -in $channels) {
        gh release upload $channel $feed --repo $repo --clobber
    } else {
        gh release create $channel $feed --repo $repo --prerelease --latest=false --target main `
            --title 'Continuum beta update feed' --notes 'Machine-readable update feed for installed Continuum betas.'
    }
} finally {
    Remove-Item -LiteralPath (Join-Path $temp 'latest.json') -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $temp
}
