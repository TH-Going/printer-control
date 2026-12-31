param(
    [int]$LocalPort = 19100,
    [string]$PrinterName = "Brother DCP-7195DW (远程)",
    [string]$PreferredDriver = "Brother DCP-7195DW Printer",
    [string]$ResourceDir = $PSScriptRoot,
    [string]$LogFile = ""
)

$ErrorActionPreference = "Stop"
$portName = "PRINTER_RELAY_$LocalPort"

function Write-Log([string]$msg) {
    $line = "[$(Get-Date -Format 'HH:mm:ss')] $msg"
    Write-Host $line
    if (-not [string]::IsNullOrWhiteSpace($LogFile)) {
        Add-Content -Path $LogFile -Value $line -Encoding UTF8 -ErrorAction SilentlyContinue
    }
}

function Resolve-And-Install-Driver {
    # 1. If preferred Brother driver is already registered, use it immediately
    if (Get-PrinterDriver -Name $PreferredDriver -ErrorAction SilentlyContinue) {
        Write-Log "Driver already installed: $PreferredDriver"
        return [string]$PreferredDriver
    }

    # 2. Import bundled Brother official signed INF driver from resources\driver\
    $driverDir = Join-Path $ResourceDir "driver"
    $infFile = Join-Path $driverDir "BRPRM17A.INF"
    if (-not (Test-Path $infFile)) {
        $found = Get-ChildItem -Path $driverDir -Filter "*.inf" -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($found) { $infFile = $found.FullName }
    }

    if ($infFile -and (Test-Path $infFile)) {
        Write-Log "Importing bundled driver INF: $infFile"
        $pnpOut = & pnputil.exe /add-driver "$infFile" /install 2>&1
        Write-Log ("pnputil exit=" + $LASTEXITCODE)
        try {
            Add-PrinterDriver -Name $PreferredDriver -ErrorAction Stop
            Write-Log "Registered Brother driver: $PreferredDriver"
            return [string]$PreferredDriver
        } catch {
            Write-Log ("Brother driver register fallback: " + $_.Exception.Message)
        }
    }

    # 3. Fallback to Windows built-in Microsoft PCL6 Class Driver
    $fallback = "Microsoft PCL6 Class Driver"
    if (-not (Get-PrinterDriver -Name $fallback -ErrorAction SilentlyContinue)) {
        Write-Log "Registering built-in fallback driver: $fallback"
        Add-PrinterDriver -Name $fallback -ErrorAction Stop
    }
    return [string]$fallback
}

try {
    $spooler = Get-Service -Name Spooler -ErrorAction SilentlyContinue
    if ($spooler -and $spooler.Status -ne "Running") {
        Write-Log "Starting Print Spooler service..."
        Start-Service -Name Spooler -ErrorAction SilentlyContinue
        Start-Sleep -Seconds 1
    }

    [string]$driverName = Resolve-And-Install-Driver
    Write-Log "Selected driver: $driverName"

    if (-not (Get-PrinterPort -Name $portName -ErrorAction SilentlyContinue)) {
        Write-Log "Creating Standard TCP/IP port $portName -> 127.0.0.1:$LocalPort"
        Add-PrinterPort -Name $portName -PrinterHostAddress "127.0.0.1" -PortNumber $LocalPort
    }

    # Disable SNMP status probe so Windows never falsely marks 127.0.0.1 offline
    $regPath = "HKLM:\SYSTEM\CurrentControlSet\Control\Print\Monitors\Standard TCP/IP Port\Ports\$portName"
    if (Test-Path $regPath) {
        Set-ItemProperty -Path $regPath -Name "SNMP Enabled" -Value 0 -ErrorAction SilentlyContinue
        Write-Log "Disabled SNMP probe on $portName"
    }

    $existing = Get-Printer -Name $PrinterName -ErrorAction SilentlyContinue
    if (-not $existing) {
        Write-Log "Creating printer '$PrinterName'..."
        Add-Printer -Name $PrinterName -DriverName $driverName -PortName $portName
    } else {
        Write-Log "Updating printer '$PrinterName'..."
        Set-Printer -Name $PrinterName -DriverName $driverName -PortName $portName
    }

    Write-Log "SUCCESS: Printer '$PrinterName' ready with driver '$driverName' on port '$portName'"
    exit 0
} catch {
    Write-Log ("ERROR: " + $_.Exception.Message)
    exit 1
}
