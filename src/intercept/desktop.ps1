# Points the Claude desktop app on this Windows machine at an anthroxy router,
# and takes that back with -Undo. The router rendered it from its configuration.
#
#   powershell -ExecutionPolicy Bypass -File anthroxy-desktop.ps1
#   powershell -ExecutionPolicy Bypass -File anthroxy-desktop.ps1 -Undo
#
# Run it as the user of the app, not in a window opened as administrator: that
# window may belong to another account. Windows asks for administrator rights
# for the first two of the three things it changes:
#
#   - the router's certificate authority, in the Local Machine Root store
#   - egressProxyUrl in HKLM\SOFTWARE\Policies\Claude, for every account of the
#     machine, and disableWslSessions = false beside it
#   - modelSettings.<model>.autoCompactWindow in .claude\settings.json of the
#     user's profile, for the router's models that declare a window
param([switch] $Undo)

$ErrorActionPreference = 'Stop'

# <values>

$PolicyKey = 'SOFTWARE\Policies\Claude'
$SettingsPath = Join-Path $env:USERPROFILE '.claude\settings.json'
$WindowsPowerShell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'

# System.Web.Extensions exists in Windows PowerShell only, and PowerShell 7
# rewrites date strings when it reads JSON.
if ($PSVersionTable.PSEdition -eq 'Core') {
    $again = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $PSCommandPath)
    if ($Undo) { $again += '-Undo' }
    & $WindowsPowerShell $again
    exit $LASTEXITCODE
}

function Test-Listener([string] $Url) {
    try {
        $uri = [Uri] $Url
        (New-Object Net.Sockets.TcpClient -ArgumentList $uri.DnsSafeHost, $uri.Port).Close()
        return $true
    } catch {
        return $false
    }
}

# The names of the values under the policy key of $Hive.
function Get-PolicyNames([Microsoft.Win32.RegistryKey] $Hive) {
    $key = $Hive.OpenSubKey($PolicyKey)
    if ($null -ne $key) { $key.GetValueNames() }
}

# Whether the machine policy is what this script writes, for any router.
function Test-OwnPolicy {
    $names = @(Get-PolicyNames ([Microsoft.Win32.Registry]::LocalMachine) | Sort-Object)
    return ($names -join ' ') -eq 'disableWslSessions egressProxyUrl' -and
        [Microsoft.Win32.Registry]::GetValue("HKEY_LOCAL_MACHINE\$PolicyKey", 'disableWslSessions', $null) -eq 'false'
}

function Get-EgressProxy {
    return [Microsoft.Win32.Registry]::GetValue("HKEY_LOCAL_MACHINE\$PolicyKey", 'egressProxyUrl', $null)
}

function Test-Trusted([string] $Thumbprint) {
    return Test-Path "Cert:\LocalMachine\Root\$Thumbprint"
}

# What only an administrator may write: the Local Machine Root store and the
# machine policy. Any policy makes the app take the machine for a managed one
# and refuse Code sessions inside WSL; only disableWslSessions = false in the
# machine policy, not in a user's, allows them again. It calls nothing else in
# this file: Invoke-MachineState hands its text to an elevated process.
function Set-MachineState {
    param([string] $PolicyKey, [string] $ProxyUrl, [string] $CaBase64, [bool] $Undo)
    $ca = New-Object Security.Cryptography.X509Certificates.X509Certificate2 -ArgumentList (, [Convert]::FromBase64String($CaBase64))
    $store = New-Object Security.Cryptography.X509Certificates.X509Store -ArgumentList 'Root', 'LocalMachine'
    $store.Open('ReadWrite')
    if ($Undo) { $store.Remove($ca) } else { $store.Add($ca) }
    $store.Close()
    if (-not $Undo) {
        [Microsoft.Win32.Registry]::SetValue("HKEY_LOCAL_MACHINE\$PolicyKey", 'egressProxyUrl', $ProxyUrl)
        [Microsoft.Win32.Registry]::SetValue("HKEY_LOCAL_MACHINE\$PolicyKey", 'disableWslSessions', 'false')
        return
    }
    $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey($PolicyKey, $true)
    if ($null -ne $key -and $key.GetValue('egressProxyUrl') -ceq $ProxyUrl) {
        $key.DeleteValue('egressProxyUrl')
        $key.DeleteValue('disableWslSessions', $false)
    }
}

# Runs Set-MachineState, in an elevated process when this one is not. The
# process gets its text and values on its command line - a file could be changed
# before the administrator agrees, or be out of the other account's reach.
function Invoke-MachineState([Security.Cryptography.X509Certificates.X509Certificate2] $Ca, [bool] $Undo) {
    $user = [Security.Principal.WindowsIdentity]::GetCurrent()
    $caBase64 = [Convert]::ToBase64String($Ca.RawData)
    if (([Security.Principal.WindowsPrincipal] $user).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        Set-MachineState $PolicyKey $ProxyUrl $caBase64 $Undo
        return
    }
    $url = [Management.Automation.Language.CodeGeneration]::EscapeSingleQuotedStringContent($ProxyUrl)
    $command = @"
`$ErrorActionPreference = 'Stop'
function Set-MachineState { ${function:Set-MachineState} }
try {
    Set-MachineState '$PolicyKey' '$url' '$caBase64' `$$Undo
} catch {
    Write-Host `$_.Exception.GetBaseException().Message
    Read-Host 'Press Enter to close'
    exit 1
}
"@
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($command))
    Write-Host 'Windows now asks for administrator rights.'
    $process = Start-Process $WindowsPowerShell -Verb RunAs -Wait -PassThru -ArgumentList '-NoProfile', '-EncodedCommand', $encoded
    if ($process.ExitCode) {
        throw "the administrator step ended with exit code $($process.ExitCode)"
    }
}

# Gives each of $ModelWindows its autoCompactWindow in the settings file at
# $Path, or with $Undo removes those that still hold the router's value. Every
# other value stays. The previous file is copied beside it; a file with nothing
# to change is not written, and one this cannot read throws unwritten.
function Update-ModelWindows([string] $Path, [object[]] $ModelWindows, [bool] $Undo) {
    # Throws on bytes that are not UTF-8.
    $utf8 = New-Object Text.UTF8Encoding -ArgumentList $false, $true
    $exists = Test-Path -LiteralPath $Path
    $text = ''
    if ($exists) { $text = [IO.File]::ReadAllText($Path, $utf8) }

    # The reader behind ConvertFrom-Json. Its dictionaries keep names apart
    # that differ in case only, which objects cannot, and it refuses nesting
    # past 100, where ConvertTo-Json would cut the file short.
    Add-Type -AssemblyName System.Web.Extensions
    $reader = New-Object Web.Script.Serialization.JavaScriptSerializer
    $reader.MaxJsonLength = [int]::MaxValue
    $settings = New-Object 'Collections.Generic.Dictionary[string,object]'
    try {
        if ($text.Trim()) { $settings = $reader.DeserializeObject($text) }
    } catch {
        # The message ends with the whole file.
        throw "it is not JSON: $($_.Exception.GetBaseException().Message -replace '(?s) \(\d+\): .*')"
    }
    if ($settings -isnot [Collections.IDictionary]) { throw 'it does not hold a JSON object' }

    $models = $null
    if ($settings.ContainsKey('modelSettings')) {
        $models = $settings['modelSettings']
        if ($models -isnot [Collections.IDictionary]) { throw 'its modelSettings is not an object' }
    } elseif (-not $Undo) {
        $models = New-Object 'Collections.Generic.Dictionary[string,object]'
        $settings['modelSettings'] = $models
    } else {
        return
    }

    $changed = $false
    foreach ($entry in $ModelWindows) {
        $name = $entry.Model
        $model = $null
        if ($models.ContainsKey($name)) {
            $model = $models[$name]
            if ($model -isnot [Collections.IDictionary]) { throw "its modelSettings.$name is not an object" }
        } elseif (-not $Undo) {
            $model = New-Object 'Collections.Generic.Dictionary[string,object]'
            $models[$name] = $model
        } else {
            continue
        }
        $current = $null
        if ($model.ContainsKey('autoCompactWindow')) { $current = $model['autoCompactWindow'] }
        $ours = ($current -is [int] -or $current -is [long]) -and $current -eq $entry.Window
        if ($ours -ne $Undo) { continue }
        $changed = $true
        if (-not $Undo) {
            $model['autoCompactWindow'] = $entry.Window
            continue
        }
        [void] $model.Remove('autoCompactWindow')
        # psbase: a plain .Count would be the entry of that name.
        if ($model.psbase.Count -eq 0) { [void] $models.Remove($name) }
    }
    if (-not $changed) { return }
    if ($models.psbase.Count -eq 0) { [void] $settings.Remove('modelSettings') }

    # ConvertTo-Json indents by the length of the names, and writes < > & ' as
    # \u003c and so on. No string holds a line break, so lines are its units.
    $depth = 0
    $lines = foreach ($line in (ConvertTo-Json -InputObject $settings -Depth 100) -split '\r?\n') {
        $line = $line.Trim() -replace '^("(?:\\.|[^"\\])*"):  ', '$1: '
        if (-not $line) { continue }
        if ($line -match '^[}\]]') { $depth-- }
        '  ' * $depth + $line
        if ($line -match '[{\[]$') { $depth++ }
    }
    $json = ($lines -join "`n") -replace '([{\[])\n *([}\]])', '$1$2'
    $json = [regex]::Replace($json, '\\(?:u00(3c|3e|26|27)|.)', {
        param($escape)
        if (-not $escape.Groups[1].Success) { return $escape.Value }
        return [string] [char] [Convert]::ToInt32($escape.Groups[1].Value, 16)
    })
    if ($exists) {
        $backup = "$Path.anthroxy-$(Get-Date -Format yyyyMMdd-HHmmss).bak"
        [IO.File]::Copy($Path, $backup)
        Write-Host "The previous settings.json is kept as $backup"
    } else {
        [void] [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($Path))
    }
    [IO.File]::WriteAllText($Path, "$json`n", (New-Object Text.UTF8Encoding -ArgumentList $false))
}

$ca = New-Object Security.Cryptography.X509Certificates.X509Certificate2 -ArgumentList (, ([byte[]] -split ($CaHex -replace '..', '0x$& ')))
$proxy = Get-EgressProxy
$userPolicy = @(Get-PolicyNames ([Microsoft.Win32.Registry]::CurrentUser)) -join ', '
try {
    if ($Undo) {
        if ((Test-Trusted $ca.Thumbprint) -or $proxy -ceq $ProxyUrl) {
            Invoke-MachineState $ca $true
            if ((Test-Trusted $ca.Thumbprint) -or (Get-EgressProxy) -ceq $ProxyUrl) { throw 'the certificate or egressProxyUrl is still there' }
        }
        if ($proxy -and $proxy -cne $ProxyUrl) { Write-Host "egressProxyUrl is $proxy, not this router: left alone." }
        Write-Host 'The app no longer uses the router, and its certificate is not trusted here.'
        if ($userPolicy) { Write-Host "HKCU\$PolicyKey, not written by this script, still holds: $userPolicy." }
    } else {
        if (@(Get-PolicyNames ([Microsoft.Win32.Registry]::LocalMachine)).Count -gt 0 -and -not (Test-OwnPolicy)) {
            throw "HKLM\$PolicyKey holds a policy this script did not write. Nothing was changed."
        }
        if (-not (Test-Listener $ProxyUrl)) {
            throw "nothing accepts a connection at $ProxyUrl, and the app would have no network. Start the router and run this again. Nothing was changed."
        }
        if (-not (Test-Trusted $ca.Thumbprint) -or $proxy -cne $ProxyUrl) {
            if ($proxy -and $proxy -cne $ProxyUrl) { Write-Host "egressProxyUrl was $proxy and is replaced." }
            Invoke-MachineState $ca $false
            if (-not (Test-Trusted $ca.Thumbprint) -or (Get-EgressProxy) -cne $ProxyUrl) { throw 'the certificate or egressProxyUrl did not take' }
        }
        Write-Host "The app goes through $ProxyUrl, and its certificate is trusted here."
        if ($userPolicy) { Write-Host "With a machine policy the app does not read HKCU\$PolicyKey, which holds: $userPolicy." }
    }
} catch {
    Write-Host "Stopped: $($_.Exception.GetBaseException().Message)" -ForegroundColor Red
    exit 1
}

$code = 0
if ($ModelWindows.Count -gt 0) {
    try {
        Update-ModelWindows $SettingsPath $ModelWindows $Undo
        if ($Undo) {
            Write-Host "The router's model windows are not in $SettingsPath."
        } else {
            Write-Host "The router's model windows are in $SettingsPath."
        }
    } catch {
        Write-Host "The model windows are not done, and $SettingsPath is as it was: $($_.Exception.GetBaseException().Message). Mend it and run this again." -ForegroundColor Red
        $code = 1
    }
}
Write-Host 'Now quit the Claude app from its icon in the tray, and open it again.'
exit $code
