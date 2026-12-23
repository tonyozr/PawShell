# Builds the driver with Visual Studio's compiler and Microsoft's WDK package unpacked to -Wdk (its folder `c`). Installs nothing.
param([Parameter(Mandatory)][string]$Wdk, [string]$Out = "$PSScriptRoot\out")
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force $Out | Out-Null
$vs = 'C:\Program Files\Microsoft Visual Studio\2022\Community'
$cl = Get-ChildItem "$vs\VC\Tools\MSVC\*\bin\Hostx64\x64\cl.exe" | Sort-Object FullName | Select-Object -Last 1
$vc = $cl.Directory.Parent.Parent.Parent.FullName
$sdk = 'C:\Program Files (x86)\Windows Kits\10'; $v = '10.0.26100.0'; $w = '10.0.28000.0'
$inc = "$Wdk\Include\wdf\umdf\2.25", "$Wdk\Include\$w\um\iddcx\1.10", "$vc\include", "$sdk\Include\$v\ucrt", "$sdk\Include\$v\um", "$sdk\Include\$v\shared", "$sdk\Include\$v\winrt", "$Wdk\Include\$w\um", "$Wdk\Include\$w\shared" | ForEach-Object { "/I$_" }
$lib = "$vc\lib\x64", "$sdk\Lib\$v\ucrt\x64", "$sdk\Lib\$v\um\x64", "$Wdk\Lib\wdf\umdf\x64\2.25", "$Wdk\Lib\$w\um\x64\iddcx\1.10", "$Wdk\Lib\$w\um\x64" | ForEach-Object { "/LIBPATH:$_" }
& $cl.FullName /nologo /std:c++17 /EHsc /O2 /MT /W3 /wd4005 /Zi /GS /guard:cf /DUNICODE /D_UNICODE /D_WIN64 /D_AMD64_ /DAMD64 /D_ATL_NO_WIN_SUPPORT /DUMDF_DRIVER /DUMDF_VERSION_MAJOR=2 /DUMDF_VERSION_MINOR=25 /DUMDF_MINIMUM_VERSION_REQUIRED=25 /DIDDCX_VERSION_MAJOR=1 /DIDDCX_VERSION_MINOR=10 /DIDDCX_MINIMUM_VERSION_REQUIRED=10 @inc "/Fo$Out\\" "/Fd$Out\\" "$PSScriptRoot\driver\Driver.cpp" /LD "/Fe$Out\PawSplit.dll" /link /guard:cf /DEBUG @lib WdfDriverStubUm.lib IddCxStub.lib OneCoreUAP.lib avrt.lib dxgi.lib d3d11.lib ntdll.lib ole32.lib
if ($LASTEXITCODE) { throw 'compile' }
Copy-Item "$PSScriptRoot\driver\PawSplit.inf" $Out -Force
Get-Item "$Out\PawSplit.dll", "$Out\PawSplit.inf" | Select-Object Name, Length
