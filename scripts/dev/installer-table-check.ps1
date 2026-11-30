[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$InstallerPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Set-MsiSingleRow {
    param(
        [__ComObject]$Database,
        [string]$Sql,
        [int]$ColumnCount,
        [string]$Label,
        [string]$VariableName,
        [switch]$AllowMissing
    )

    $view = $Database.OpenView($Sql)
    try {
        $view.Execute()
        $record = $view.Fetch()
        if ($null -eq $record) {
            if ($AllowMissing) {
                Set-Variable -Name $VariableName -Value $null -Scope Script
                return
            }
            throw "Expected one $Label row, found 0."
        }

        $values = @()
        for ($index = 1; $index -le $ColumnCount; $index++) {
            $values += $record.StringData($index)
        }

        $extraRecord = $view.Fetch()
        if ($null -ne $extraRecord) {
            throw "Expected exactly one $Label row, found more than one."
        }

        Set-Variable -Name $VariableName -Value $values -Scope Script
    }
    finally {
        $view.Close()
    }
}

function Get-MsiColumnValues {
    param(
        [__ComObject]$Database,
        [string]$Sql,
        [int]$Column
    )

    $view = $Database.OpenView($Sql)
    try {
        $view.Execute()
        $values = @()
        while ($true) {
            $record = $view.Fetch()
            if ($null -eq $record) {
                break
            }
            $values += $record.StringData($Column)
        }
        return $values
    }
    finally {
        $view.Close()
    }
}

function Get-MsiRows {
    param(
        [__ComObject]$Database,
        [string]$Sql,
        [int]$ColumnCount,
        [string]$VariableName
    )

    $view = $Database.OpenView($Sql)
    try {
        $view.Execute()
        $rows = @()
        while ($true) {
            $record = $view.Fetch()
            if ($null -eq $record) {
                break
            }

            $values = @()
            for ($index = 1; $index -le $ColumnCount; $index++) {
                $values += $record.StringData($index)
            }
            $rows += [pscustomobject]@{ values = $values }
        }
        Set-Variable -Name $VariableName -Value $rows -Scope Script
    }
    finally {
        $view.Close()
    }
}

function Assert-Equals {
    param(
        [string]$Actual,
        [string]$Expected,
        [string]$Label
    )

    if ($Actual -ne $Expected) {
        throw "$Label was unexpected. Expected '$Expected', got '$Actual'."
    }
}

function Test-AllowedUserSidShape {
    param([string]$Sid)

    return $Sid -cmatch '^S-1-\d+(?:-\d+)+$'
}

function Assert-AllowedUserSidShapeExamples {
    if (-not (Test-AllowedUserSidShape -Sid "S-1-5-21-1-2-3-1001")) {
        throw "SID shape validator rejected a valid user SID example."
    }
    foreach ($sid in @(
        "",
        " S-1-5-21-1",
        "S-1-5-21-1 ",
        "S-1-not-a-sid",
        "S-1-5--21",
        "S-1-5-21-",
        "S-1-5-21-abc",
        "S-1-5-21-1);(A;;GA;;;WD",
        "S-2-5-21-1"
    )) {
        if (Test-AllowedUserSidShape -Sid $sid) {
            throw "SID shape validator accepted malformed example: $sid"
        }
    }
}

function Assert-LaunchConditionContains {
    param(
        [string[]]$Conditions,
        [string]$Needle
    )

    $match = $Conditions | Where-Object { $_ -like "*$Needle*" } | Select-Object -First 1
    if ($null -eq $match) {
        throw "LaunchCondition table did not contain expected SID validation fragment: $Needle"
    }
}

$InstallerPath = (Resolve-Path -LiteralPath $InstallerPath).Path
$installer = New-Object -ComObject WindowsInstaller.Installer
$database = $installer.OpenDatabase($InstallerPath, 0)

Set-MsiSingleRow -Database $database -Sql 'SELECT `Component_`, `Root`, `Key`, `InstallMode`, `Condition` FROM `Wix4RemoveRegistryKeyEx` WHERE `RemoveRegistryKeyEx` = ''RemoveAdministratorInputConsent''' -ColumnCount 5 -Label 'administrator input registry removal' -VariableName 'adminConsentRow'
Assert-Equals -Actual $adminConsentRow[0] -Expected 'BoundlessInputInjectorPayloadComponent' -Label 'AdminConsent.Component'
Assert-Equals -Actual $adminConsentRow[1] -Expected '2' -Label 'AdminConsent.HKLM'
Assert-Equals -Actual $adminConsentRow[2] -Expected 'SOFTWARE\Boundless\AdministratorInput' -Label 'AdminConsent.Key'
Assert-Equals -Actual $adminConsentRow[3] -Expected '2' -Label 'AdminConsent.UninstallMode'
Assert-Equals -Actual $adminConsentRow[4] -Expected 'REMOVE = "ALL" AND NOT UPGRADINGPRODUCTCODE' -Label 'AdminConsent.UninstallOnlyCondition'
Set-MsiSingleRow -Database $database -Sql "SELECT Action, Type, Source FROM CustomAction WHERE Target = 'WixRemoveRegistryKeysEx'" -ColumnCount 3 -Label 'checked WiX registry scheduler' -VariableName 'adminConsentAction'
Assert-Equals -Actual $adminConsentAction[0] -Expected 'ScheduleAdministratorInputConsentRemoval' -Label 'AdminConsent.Scheduler'
Assert-Equals -Actual $adminConsentAction[1] -Expected '1' -Label 'AdminConsent.CheckedImmediateDll'
Assert-Equals -Actual $adminConsentAction[2] -Expected 'Wix4UtilCA_X64' -Label 'AdminConsent.SchedulerSource'
Set-MsiSingleRow -Database $database -Sql "SELECT Condition, Sequence FROM InstallExecuteSequence WHERE Action = 'ScheduleAdministratorInputConsentRemoval'" -ColumnCount 2 -Label 'registry scheduler sequence' -VariableName 'adminConsentSequence'
Assert-Equals -Actual $adminConsentSequence[0] -Expected '' -Label 'AdminConsent.SchedulerCondition'
Set-MsiSingleRow -Database $database -Sql "SELECT Sequence FROM InstallExecuteSequence WHERE Action = 'RemoveRegistryValues'" -ColumnCount 1 -Label 'RemoveRegistryValues sequence' -VariableName 'adminRegistrySequence'
Set-MsiSingleRow -Database $database -Sql "SELECT Sequence FROM InstallExecuteSequence WHERE Action = 'StopServices'" -ColumnCount 1 -Label 'StopServices sequence' -VariableName 'adminStopServicesSequence'
if ([int]$adminConsentSequence[1] -ge [int]$adminRegistrySequence[0] -or
    [int]$adminConsentSequence[1] -le [int]$adminStopServicesSequence[0]) {
    throw 'Administrator input registry removal must be scheduled after service stop and before RemoveRegistryValues.'
}

Set-MsiSingleRow -Database $database -Sql "SELECT Property, Value FROM Property WHERE Property = 'SecureCustomProperties'" -ColumnCount 2 -Label "SecureCustomProperties" -VariableName "secureRow"
$secureCustomProperties = [string]@($secureRow)[1]
if (($secureCustomProperties -split ';') -notcontains "BOUNDLESS_ALLOWED_USER_SID") {
    throw "SecureCustomProperties does not include BOUNDLESS_ALLOWED_USER_SID. Value=$secureCustomProperties"
}

Assert-AllowedUserSidShapeExamples
$launchConditions = Get-MsiColumnValues -Database $database -Sql "SELECT Condition FROM LaunchCondition" -Column 1
Assert-LaunchConditionContains -Conditions $launchConditions -Needle 'BOUNDLESS_ALLOWED_USER_SID << "S-1-"'
Assert-LaunchConditionContains -Conditions $launchConditions -Needle 'BOUNDLESS_ALLOWED_USER_SID >< " "'
Assert-LaunchConditionContains -Conditions $launchConditions -Needle 'BOUNDLESS_ALLOWED_USER_SID >< "--"'
Assert-LaunchConditionContains -Conditions $launchConditions -Needle 'BOUNDLESS_ALLOWED_USER_SID >> "-"'
Assert-LaunchConditionContains -Conditions $launchConditions -Needle 'BOUNDLESS_ALLOWED_USER_SID >< "n"'
Assert-LaunchConditionContains -Conditions $launchConditions -Needle 'BOUNDLESS_ALLOWED_USER_SID >< "-S"'
$launchDescriptions = Get-MsiColumnValues -Database $database -Sql "SELECT Description FROM LaunchCondition" -Column 1
if (-not ($launchDescriptions | Where-Object { $_ -like "*Boundless-*-windows-x64-install.ps1*" } | Select-Object -First 1)) {
    throw "LaunchCondition table did not direct raw-MSI users to the SID-selecting install helper."
}

Set-MsiSingleRow -Database $database -Sql "SELECT Name, DisplayName, ServiceType, StartType, ErrorControl, StartName, Arguments, Component_, Description FROM ServiceInstall WHERE ServiceInstall = 'BoundlessServiceInstall'" -ColumnCount 9 -Label "ServiceInstall" -VariableName "serviceInstall"
Assert-Equals -Actual $serviceInstall[0] -Expected "BoundlessService" -Label "ServiceInstall.Name"
Assert-Equals -Actual $serviceInstall[1] -Expected "Boundless Service" -Label "ServiceInstall.DisplayName"
Assert-Equals -Actual $serviceInstall[2] -Expected "16" -Label "ServiceInstall.ServiceType"
Assert-Equals -Actual $serviceInstall[3] -Expected "2" -Label "ServiceInstall.StartType"
Assert-Equals -Actual $serviceInstall[4] -Expected "1" -Label "ServiceInstall.ErrorControl"
if ($serviceInstall[5] -notin @("", "LocalSystem")) {
    throw "ServiceInstall.StartName should be empty or LocalSystem for LocalSystem account, got '$($serviceInstall[5])'."
}
Assert-Equals -Actual $serviceInstall[6] -Expected "--allowed-user-sid=[BOUNDLESS_ALLOWED_USER_SID]" -Label "ServiceInstall.Arguments"
Assert-Equals -Actual $serviceInstall[7] -Expected "BoundlessServicePayloadComponent" -Label "ServiceInstall.Component_"
Assert-Equals -Actual $serviceInstall[8] -Expected "Boundless service-mode daemon host." -Label "ServiceInstall.Description"

Set-MsiSingleRow -Database $database -Sql "SELECT Name, Event, Wait, Component_ FROM ServiceControl WHERE ServiceControl = 'BoundlessServiceControl'" -ColumnCount 4 -Label "ServiceControl" -VariableName "serviceControl"
Assert-Equals -Actual $serviceControl[0] -Expected "BoundlessService" -Label "ServiceControl.Name"
if ((([int]$serviceControl[1]) -band 1) -eq 0 -or (([int]$serviceControl[1]) -band 2) -eq 0 -or (([int]$serviceControl[1]) -band 32) -eq 0 -or (([int]$serviceControl[1]) -band 128) -eq 0) {
    throw "ServiceControl.Event does not include start-on-install, stop-on-install, stop-on-uninstall, and remove-on-uninstall bits: $($serviceControl[1])"
}
Assert-Equals -Actual $serviceControl[2] -Expected "1" -Label "ServiceControl.Wait"
Assert-Equals -Actual $serviceControl[3] -Expected "BoundlessServicePayloadComponent" -Label "ServiceControl.Component_"

Set-MsiSingleRow -Database $database -Sql "SELECT Directory_, KeyPath FROM Component WHERE Component = 'BoundlessServicePayloadComponent'" -ColumnCount 2 -Label "service Component" -VariableName "component"
Assert-Equals -Actual $component[0] -Expected "INSTALLDIR" -Label "Component.Directory_"
Assert-Equals -Actual $component[1] -Expected "ServiceBinaryFile" -Label "Component.KeyPath"

Set-MsiSingleRow -Database $database -Sql "SELECT FileName, Component_ FROM File WHERE File = 'ServiceBinaryFile'" -ColumnCount 2 -Label "service File" -VariableName "file"
if ($file[0] -notmatch '(^|[|])boundless-service\.exe$') {
    throw "ServiceBinaryFile does not install boundless-service.exe: $($file[0])"
}
Assert-Equals -Actual $file[1] -Expected "BoundlessServicePayloadComponent" -Label "File.Component_"

Set-MsiSingleRow -Database $database -Sql "SELECT Directory_, KeyPath, Attributes FROM Component WHERE Component = 'BoundlessInputInjectorPayloadComponent'" -ColumnCount 3 -Label "input injector Component" -VariableName "inputInjectorComponent"
if (([int]$inputInjectorComponent[2] -band 256) -eq 0) {
    throw 'Administrator input consent removal requires the 64-bit registry view of the input injector component.'
}
Assert-Equals -Actual $inputInjectorComponent[0] -Expected "INSTALLDIR" -Label "InputInjector.Component.Directory_"
Assert-Equals -Actual $inputInjectorComponent[1] -Expected "InputInjectorBinaryFile" -Label "InputInjector.Component.KeyPath"

Set-MsiSingleRow -Database $database -Sql "SELECT FileName, Component_ FROM File WHERE File = 'InputInjectorBinaryFile'" -ColumnCount 2 -Label "input injector File" -VariableName "inputInjectorFile"
if ($inputInjectorFile[0] -notmatch '(^|[|])boundless-input-injector\.exe$') {
    throw "InputInjectorBinaryFile does not install boundless-input-injector.exe: $($inputInjectorFile[0])"
}
Assert-Equals -Actual $inputInjectorFile[1] -Expected "BoundlessInputInjectorPayloadComponent" -Label "InputInjectorFile.Component_"

Get-MsiRows -Database $database -Sql 'SELECT * FROM `Wix4CloseApplication`' -ColumnCount 9 -VariableName "closeApplicationRows"
$closeApplicationRows = @($closeApplicationRows)
$inputInjectorCloseRows = @($closeApplicationRows | Where-Object { $_.values[0] -eq "CloseBoundlessInputInjector" })
if ($inputInjectorCloseRows.Count -ne 1) {
    throw "Expected exactly one CloseBoundlessInputInjector row, found $($inputInjectorCloseRows.Count)."
}
$inputInjectorClose = $inputInjectorCloseRows[0].values
Assert-Equals -Actual $inputInjectorClose[1] -Expected "boundless-input-injector.exe" -Label "InputInjectorClose.Target"
Assert-Equals -Actual $inputInjectorClose[2] -Expected "Boundless elevated input injector" -Label "InputInjectorClose.Description"
if ((([int]$inputInjectorClose[4]) -band 32) -eq 0) {
    throw "CloseBoundlessInputInjector must suppress a restart prompt. Attributes=$($inputInjectorClose[4])"
}
Assert-Equals -Actual $inputInjectorClose[7] -Expected "1" -Label "InputInjectorClose.TerminateExitCode"

Set-MsiSingleRow -Database $database -Sql "SELECT FileName, Component_ FROM File WHERE File = 'InstallHelperScriptFile'" -ColumnCount 2 -Label "install helper File" -VariableName "installHelperFile"
if ($installHelperFile[0] -notmatch '(^|[|])Boundless-Install\.ps1$') {
    throw "InstallHelperScriptFile does not install Boundless-Install.ps1: $($installHelperFile[0])"
}
Assert-Equals -Actual $installHelperFile[1] -Expected "BoundlessPayloadComponent" -Label "InstallHelperScriptFile.Component_"

Set-MsiSingleRow -Database $database -Sql "SELECT Directory_, KeyPath FROM Component WHERE Component = 'BoundlessStatusFixtureComponent'" -ColumnCount 2 -Label "status fixture Component" -VariableName "statusFixtureComponent"
Assert-Equals -Actual $statusFixtureComponent[0] -Expected "BoundlessFixturesDirectory" -Label "StatusFixture.Component.Directory_"
Assert-Equals -Actual $statusFixtureComponent[1] -Expected "DaemonStatusFixtureFile" -Label "StatusFixture.Component.KeyPath"

Set-MsiSingleRow -Database $database -Sql "SELECT FileName, Component_ FROM File WHERE File = 'DaemonStatusFixtureFile'" -ColumnCount 2 -Label "daemon status fixture File" -VariableName "statusFixtureFile"
if ($statusFixtureFile[0] -notmatch '(^|[|])daemon-status-single-line\.txt$') {
    throw "DaemonStatusFixtureFile does not install daemon-status-single-line.txt: $($statusFixtureFile[0])"
}
Assert-Equals -Actual $statusFixtureFile[1] -Expected "BoundlessStatusFixtureComponent" -Label "DaemonStatusFixtureFile.Component_"

Set-MsiSingleRow -Database $database -Sql "SELECT Directory_Parent, DefaultDir FROM Directory WHERE Directory = 'INSTALLDIR'" -ColumnCount 2 -Label "INSTALLDIR Directory" -VariableName "installDir"
Assert-Equals -Actual $installDir[0] -Expected "ProgramFiles64Folder" -Label "INSTALLDIR.Directory_Parent"
if ($installDir[1] -notmatch '(^|[|])Boundless$') {
    throw "INSTALLDIR.DefaultDir was unexpected. Expected long name Boundless, got '$($installDir[1])'."
}

Set-MsiSingleRow -Database $database -Sql "SELECT Directory_Parent, DefaultDir FROM Directory WHERE Directory = 'BoundlessFixturesDirectory'" -ColumnCount 2 -Label "fixtures Directory" -VariableName "fixturesDir"
Assert-Equals -Actual $fixturesDir[0] -Expected "INSTALLDIR" -Label "FixturesDirectory.Directory_Parent"
if ($fixturesDir[1] -notmatch '(^|[|])fixtures$') {
    throw "BoundlessFixturesDirectory.DefaultDir was unexpected. Expected long name fixtures, got '$($fixturesDir[1])'."
}

$summary = [ordered]@{
    installer_path = $InstallerPath
    secure_custom_properties = $secureCustomProperties
    service_name = $serviceInstall[0]
    service_arguments = $serviceInstall[6]
    service_start_type = "auto"
    service_component = $serviceInstall[7]
    service_control_event = [int]$serviceControl[1]
    service_binary_file = $file[0]
    input_injector_component = "BoundlessInputInjectorPayloadComponent"
    input_injector_binary_file = $inputInjectorFile[0]
    input_injector_close_target = $inputInjectorClose[1]
    input_injector_close_terminate_exit_code = [int]$inputInjectorClose[7]
    admin_input_consent_registry_key = "HKLM\$($adminConsentRow[2])"
    admin_input_consent_cleanup_condition = $adminConsentRow[4]
    admin_input_consent_scheduler_sequence = [int]$adminConsentSequence[1]
    admin_input_consent_cleanup_sequence = [int]$adminRegistrySequence[0]
    install_helper_file = $installHelperFile[0]
    daemon_status_fixture_file = $statusFixtureFile[0]
    install_directory_parent = $installDir[0]
    fixture_directory_parent = $fixturesDir[0]
    invalid_sid_examples_rejected = $true
    sid_launch_condition_count = @($launchConditions | Where-Object { $_ -like "*BOUNDLESS_ALLOWED_USER_SID*" }).Count
    status = "passed"
}

$summary | ConvertTo-Json -Depth 4
