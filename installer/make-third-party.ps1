# Writes THIRD-PARTY.txt: the licences of the libraries that Deskwire uses.
# Run it again after the libraries in Cargo.lock change.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$meta = (cargo metadata --format-version 1 --locked --manifest-path "$root\Cargo.toml") -join "`n" | ConvertFrom-Json
$mit = @'
Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
'@
$texts = [ordered]@{}
foreach ($p in $meta.packages | Where-Object source | Sort-Object name, version) {
    $files = @(Get-ChildItem (Split-Path $p.manifest_path) -File | Where-Object Name -match '^(licen[sc]e|notice)')
    # All of these offer MIT, unless they have a single licence file.
    $use = @($files | Where-Object Name -match 'mit|unicode')
    if (-not $use) { $use = $files }
    if ($use) {
        $list = $use | ForEach-Object { [IO.File]::ReadAllText($_.FullName) }
    } elseif ($p.license -match '\bMIT\b') {
        $who = ($p.authors -replace '\s*<[^>]*>') -join ', '
        $list = "MIT License`n`nCopyright (c) $(if ($who) { $who } else { "the $($p.name) authors" })`n`n$mit"
    } else { throw "no licence text for $($p.name)" }
    foreach ($t in $list) {
        $t = $t.Replace("`r`n", "`n").Trim()
        if (-not $texts.Contains($t)) { $texts[$t] = New-Object Collections.ArrayList }
        [void]$texts[$t].Add("$($p.name) $($p.version)")
    }
}
$out = "Deskwire uses the open source libraries below. Each list of libraries is followed by its licence.`n"
$out += "The Rust standard library is also included, under the MIT licence: https://github.com/rust-lang/rust`n"
foreach ($t in $texts.Keys) { $out += "`n$('=' * 78)`n$($texts[$t] -join ', ')`n$('-' * 78)`n$t`n" }
[IO.File]::WriteAllText("$root\THIRD-PARTY.txt", $out, (New-Object Text.UTF8Encoding($false)))
"$($texts.Count) licence texts"
