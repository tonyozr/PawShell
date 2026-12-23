# Makes the driver package in `out\package`: a catalog, signed with a key made
# for this once and deleted right after. Installs nothing, trusts nothing.
param([Parameter(Mandatory)][string]$Wdk, [string]$Out = "$PSScriptRoot\out")
$ErrorActionPreference = 'Stop'
& "$PSScriptRoot\build-driver.ps1" -Wdk $Wdk -Out $Out
$package = "$Out\package"
Remove-Item $package -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory $package | Out-Null
Copy-Item "$Out\PawSplit.dll", "$Out\PawSplit.inf" $package
$signtool = 'C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\signtool.exe'
$cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=PawSplit' -CertStoreLocation Cert:\CurrentUser\My -NotAfter (Get-Date).AddYears(10)
try {
    & $signtool sign /q /fd sha256 /sha1 $cert.Thumbprint "$package\PawSplit.dll"
    if ($LASTEXITCODE) { throw 'signtool, dll' }
    & "$Wdk\bin\10.0.28000.0\x86\Inf2Cat.exe" /driver:$package /os:10_X64
    if ($LASTEXITCODE) { throw 'inf2cat' }
    & $signtool sign /q /fd sha256 /sha1 $cert.Thumbprint "$package\PawSplit.cat"
    if ($LASTEXITCODE) { throw 'signtool, cat' }
    Export-Certificate -Cert $cert -FilePath "$Out\PawSplit.cer" | Out-Null
} finally {
    Remove-Item "Cert:\CurrentUser\My\$($cert.Thumbprint)" -DeleteKey
}
"certificate $($cert.Thumbprint)"
