; Kiseki NSIS installer hooks (Tauri v2).
;
; Pre-install:
;   1. Detect any legacy "Genshin" HKCU Run autostart key BEFORE uninstalling
;      the old Genshin app, writing a one-time `.inherit_autostart` marker into
;      `%APPDATA%\kiseki` so Kiseki's first launch restores autostart even if
;      the old uninstaller removes the Run key.
;   2. Synchronously uninstall any legacy per-user (HKCU) or per-machine (HKLM)
;      Genshin installation using `/S _?=$R1` so the uninstaller blocks until
;      completion and never races with Kiseki's installation or first launch.
;   3. During silent migration (no `/D=` and no existing Kiseki install),
;      inherit the legacy Genshin parent directory (`<parent>\Kiseki`) instead
;      of resetting a custom install path back to `%LOCALAPPDATA%\Kiseki`.
;
; Post-install:
;   1. Remove stray macOS `.lproj` directories that older versions accidentally
;      shipped at the Windows install root.
;   2. Relaunch Kiseki after silent migration from legacy Genshin when `/R` was
;      not passed (v0.3.1's updater invoked the NSIS setup with `/S` only).

!define MUI_HEADERIMAGE_RIGHT
!define MUI_HEADERIMAGE_BITMAP_NOSTRETCH

Var KisekiMigratedFromGenshin
Var KisekiLegacyInstallDir

!macro NSIS_HOOK_PREINSTALL
  Push $R0
  Push $R1
  Push $R2
  Push $R3
  Push $R4
  Push $R5
  Push $R6
  StrCpy $KisekiMigratedFromGenshin ""
  StrCpy $KisekiLegacyInstallDir ""

  ; 1. Capture legacy "Genshin" autostart key before running any old uninstaller.
  ClearErrors
  ReadRegStr $R2 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Genshin"
  StrCmp $R2 "" _kiseki_skip_inherit_autostart
  ; Task Manager disabling leaves the Run value in place and records the
  ; choice in StartupApproved (12 bytes, first byte 0x03 = disabled,
  ; 0x02 = enabled). Respect it: do not write the inherit marker, or
  ; Kiseki's first launch would re-enable autostart the user turned off.
  ; The legacy values themselves are cleaned up on first launch.
  ;
  ; NSIS has no ReadRegBin and ReadRegStr rejects REG_BINARY, so read the
  ; value through advapi32 directly (0x80000001 = HKEY_CURRENT_USER,
  ; 1 = KEY_QUERY_VALUE, 3 = REG_BINARY; System registers r10-r19 map to
  ; $R0-$R9). $R0 ends up holding the first byte, or "" when the value is
  ; missing/unreadable/not REG_BINARY/empty: every failure fails open to
  ; the enabled path, matching the Rust first-launch check.
  StrCpy $R0 ""
  StrCpy $R2 "1"
  System::Call 'advapi32::RegOpenKeyExW(i 0x80000001, w "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run", i 0, i 1, *i .r13) i .r12'
  StrCmp $R2 "0" 0 _kiseki_approved_checked
  StrCpy $R2 "1"
  System::Call 'advapi32::RegQueryValueExW(i r13, w "Genshin", i 0, *i .r15, i 0, *i .r16) i .r12'
  StrCmp $R2 "0" 0 _kiseki_approved_close
  StrCmp $R5 "3" 0 _kiseki_approved_close
  IntCmp $R6 1 _kiseki_approved_alloc _kiseki_approved_close _kiseki_approved_alloc
  _kiseki_approved_alloc:
  ; A real StartupApproved value is 12 bytes; refuse absurd sizes instead
  ; of allocating whatever a corrupt value claims.
  IntCmp $R6 4096 _kiseki_approved_read _kiseki_approved_read _kiseki_approved_close
  _kiseki_approved_read:
  System::Alloc $R6
  Pop $R4
  StrCmp $R4 "0" _kiseki_approved_close
  StrCpy $R2 "1"
  System::Call 'advapi32::RegQueryValueExW(i r13, w "Genshin", i 0, i 0, i r14, *i r16r16) i .r12'
  StrCmp $R2 "0" 0 _kiseki_approved_free
  IntCmp $R6 1 _kiseki_approved_byte _kiseki_approved_free _kiseki_approved_byte
  _kiseki_approved_byte:
  System::Call "*$R4(&i1 .r10)"
  _kiseki_approved_free:
  System::Free $R4
  _kiseki_approved_close:
  System::Call 'advapi32::RegCloseKey(i r13) i .r12'
  _kiseki_approved_checked:
  StrCmp $R0 "3" 0 _kiseki_write_inherit_autostart
    ; Disabled: also drop any stale inherit marker from an earlier install,
    ; or first launch could see Absent + marker (once the old uninstaller
    ; removes the Run value) and re-enable what the user turned off.
    ExpandEnvStrings $R3 "%APPDATA%\kiseki"
    Delete "$R3\.inherit_autostart"
    Goto _kiseki_skip_inherit_autostart
  _kiseki_write_inherit_autostart:
    ExpandEnvStrings $R3 "%APPDATA%\kiseki"
    CreateDirectory "$R3"
    ClearErrors
    FileOpen $R4 "$R3\.inherit_autostart" w
    IfErrors _kiseki_skip_inherit_autostart
      FileWrite $R4 "1"
      FileClose $R4
  _kiseki_skip_inherit_autostart:

  ; 2. Synchronously uninstall legacy per-user (HKCU) Genshin installation.
  ClearErrors
  ReadRegStr $R0 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Genshin" "UninstallString"
  StrCmp $R0 "" _kiseki_try_hklm_uninstall

  ; Strip optional surrounding quotes from UninstallString ($R0).
  StrCpy $R5 $R0 1
  StrCmp $R5 '"' 0 _kiseki_hkcu_uninst_unquoted
    StrCpy $R0 $R0 "" 1
    StrCpy $R5 $R0 1 -1
    StrCmp $R5 '"' 0 _kiseki_hkcu_uninst_unquoted
      StrCpy $R0 $R0 -1
  _kiseki_hkcu_uninst_unquoted:

  ; Read InstallLocation ($R1), or derive parent directory from $R0.
  ClearErrors
  ReadRegStr $R1 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Genshin" "InstallLocation"
  StrCmp $R1 "" 0 _kiseki_hkcu_has_instloc
    StrLen $R4 $R0
    _kiseki_hkcu_parent_loop:
      IntCmp $R4 0 _kiseki_hkcu_has_instloc _kiseki_hkcu_has_instloc
      IntOp $R4 $R4 - 1
      StrCpy $R5 $R0 1 $R4
      StrCmp $R5 "\" 0 _kiseki_hkcu_parent_loop
      StrCpy $R1 $R0 $R4
  _kiseki_hkcu_has_instloc:

  ; Strip optional surrounding quotes and trailing backslash from $R1.
  StrCpy $R5 $R1 1
  StrCmp $R5 '"' 0 _kiseki_hkcu_loc_unquoted
    StrCpy $R1 $R1 "" 1
    StrCpy $R5 $R1 1 -1
    StrCmp $R5 '"' 0 _kiseki_hkcu_loc_unquoted
      StrCpy $R1 $R1 -1
  _kiseki_hkcu_loc_unquoted:
  StrCpy $R5 $R1 1 -1
  StrCmp $R5 "\" 0 _kiseki_hkcu_run_uninst
    StrCpy $R1 $R1 -1

  _kiseki_hkcu_run_uninst:
  IfFileExists "$R0" 0 _kiseki_try_hklm_uninstall
  StrCpy $KisekiMigratedFromGenshin "1"
  StrCmp $R1 "" 0 _kiseki_hkcu_sync_uninst
    DetailPrint "Removing previous Genshin installation..."
    ExecWait '"$R0" /S'
    Goto _kiseki_try_hklm_uninstall
  _kiseki_hkcu_sync_uninst:
    StrCpy $KisekiLegacyInstallDir "$R1"
    DetailPrint "Removing previous Genshin installation..."
    ClearErrors
    ExecWait '"$R0" /S _?=$R1' $R5
    IfErrors _kiseki_try_hklm_uninstall
    IntCmp $R5 0 0 _kiseki_try_hklm_uninstall _kiseki_try_hklm_uninstall
      Delete "$R0"
      RMDir "$R1"

  _kiseki_try_hklm_uninstall:
  ; 3. Best-effort uninstall of legacy per-machine (HKLM) Genshin installation.
  ;    If this installer runs per-user without elevation, failure is ignored so
  ;    Kiseki installation is never blocked.
  ClearErrors
  ReadRegStr $R0 HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Genshin" "UninstallString"
  StrCmp $R0 "" _kiseki_done_preinstall

  StrCpy $R5 $R0 1
  StrCmp $R5 '"' 0 _kiseki_hklm_uninst_unquoted
    StrCpy $R0 $R0 "" 1
    StrCpy $R5 $R0 1 -1
    StrCmp $R5 '"' 0 _kiseki_hklm_uninst_unquoted
      StrCpy $R0 $R0 -1
  _kiseki_hklm_uninst_unquoted:

  ClearErrors
  ReadRegStr $R1 HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Genshin" "InstallLocation"
  StrCmp $R1 "" 0 _kiseki_hklm_has_instloc
    StrLen $R4 $R0
    _kiseki_hklm_parent_loop:
      IntCmp $R4 0 _kiseki_hklm_has_instloc _kiseki_hklm_has_instloc
      IntOp $R4 $R4 - 1
      StrCpy $R5 $R0 1 $R4
      StrCmp $R5 "\" 0 _kiseki_hklm_parent_loop
      StrCpy $R1 $R0 $R4
  _kiseki_hklm_has_instloc:

  StrCpy $R5 $R1 1
  StrCmp $R5 '"' 0 _kiseki_hklm_loc_unquoted
    StrCpy $R1 $R1 "" 1
    StrCpy $R5 $R1 1 -1
    StrCmp $R5 '"' 0 _kiseki_hklm_loc_unquoted
      StrCpy $R1 $R1 -1
  _kiseki_hklm_loc_unquoted:
  StrCpy $R5 $R1 1 -1
  StrCmp $R5 "\" 0 _kiseki_hklm_run_uninst
    StrCpy $R1 $R1 -1

  _kiseki_hklm_run_uninst:
  IfFileExists "$R0" 0 _kiseki_done_preinstall
  StrCmp $R1 "" _kiseki_done_preinstall
    StrCpy $KisekiMigratedFromGenshin "1"
    DetailPrint "Removing previous per-machine Genshin installation..."
    ClearErrors
    ExecWait '"$R0" /S _?=$R1' $R5
    IfErrors _kiseki_done_preinstall
    IntCmp $R5 0 0 _kiseki_done_preinstall _kiseki_done_preinstall
      StrCmp $KisekiLegacyInstallDir "" 0 +2
        StrCpy $KisekiLegacyInstallDir "$R1"
      Delete "$R0"
      RMDir "$R1"

  _kiseki_done_preinstall:
  ; 4. Inherit legacy Genshin custom install location during silent migration
  ;    (e.g., `D:\Desktop\Genshin` -> `D:\Desktop\Kiseki`) when Kiseki itself is
  ;    not already installed on this machine. Check standard Uninstall registry
  ;    keys directly (rather than internal Tauri template vars that vary across
  ;    tauri-bundler versions) and ignore stale `HKCU\Software\<mfg>\Kiseki`
  ;    leftovers from earlier uninstalls.
  ${If} ${Silent}
  ${AndIf} $KisekiLegacyInstallDir != ""
    ; An explicit `/D=<dir>` is the user's chosen install directory and
    ; must win over legacy inheritance (NSIS requires `/D=` to be the
    ; last parameter). NSIS hides `/D=` from `$CMDLINE`/`GetParameters`,
    ; so read the raw Win32 command line and scan it for a standalone
    ; `/D=` token; skip inheritance if present. The in-app updater
    ; passes only `/S /R`, so silent migration without `/D=` still
    ; inherits the legacy directory as intended.
    System::Call kernel32::GetCommandLine()t.r12
    StrLen $R4 $R2
    StrCpy $R3 "0"
    _kiseki_scan_explicit_d:
      IntCmp $R3 $R4 _kiseki_no_explicit_d _kiseki_scan_d_at _kiseki_no_explicit_d
    _kiseki_scan_d_at:
      StrCpy $R5 $R2 3 $R3
      StrCmp $R5 "/D=" 0 _kiseki_scan_d_next
        IntCmp $R3 0 _kiseki_skip_inherit_instdir
        IntOp $R6 $R3 - 1
        StrCpy $R5 $R2 1 $R6
        StrCmp $R5 " " _kiseki_skip_inherit_instdir
        StrCmp $R5 "$\t" _kiseki_skip_inherit_instdir
      _kiseki_scan_d_next:
      IntOp $R3 $R3 + 1
      Goto _kiseki_scan_explicit_d
    _kiseki_no_explicit_d:
    ClearErrors
    ReadRegStr $R2 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCTNAME}" "UninstallString"
    StrCmp $R2 "" 0 _kiseki_skip_inherit_instdir
    ClearErrors
    ReadRegStr $R2 HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCTNAME}" "UninstallString"
    StrCmp $R2 "" 0 _kiseki_skip_inherit_instdir

    StrCpy $R5 $KisekiLegacyInstallDir 8 -8
    StrCmp $R5 "\Genshin" 0 _kiseki_check_already_kiseki_dir
      StrCpy $R4 $KisekiLegacyInstallDir -8
      StrCmp $R4 "" _kiseki_skip_inherit_instdir
      StrCpy $R3 "$R4\${PRODUCTNAME}"
      Goto _kiseki_apply_inherited_instdir
    _kiseki_check_already_kiseki_dir:
      StrCpy $R5 $KisekiLegacyInstallDir 7 -7
      StrCmp $R5 "\${PRODUCTNAME}" 0 _kiseki_append_product_dir
        StrCpy $R3 "$KisekiLegacyInstallDir"
        Goto _kiseki_apply_inherited_instdir
    _kiseki_append_product_dir:
      StrCpy $R3 "$KisekiLegacyInstallDir\${PRODUCTNAME}"
    _kiseki_apply_inherited_instdir:
      StrCmp $R3 "$INSTDIR" _kiseki_skip_inherit_instdir
        StrCpy $R2 "$INSTDIR"
        StrCpy $INSTDIR "$R3"
        SetOutPath "$INSTDIR"
        ; Remove the empty default placeholder folder created before this hook.
        RMDir "$R2"
    _kiseki_skip_inherit_instdir:
  ${EndIf}

  Pop $R6
  Pop $R5
  Pop $R4
  Pop $R3
  Pop $R2
  Pop $R1
  Pop $R0
!macroend

!macro NSIS_HOOK_POSTINSTALL
  RMDir /r "$INSTDIR\zh-Hans.lproj"
  RMDir /r "$INSTDIR\zh-Hant.lproj"
  RMDir /r "$INSTDIR\ja.lproj"
  RMDir /r "$INSTDIR\ko.lproj"
  RMDir /r "$INSTDIR\de.lproj"
  RMDir /r "$INSTDIR\it.lproj"
  RMDir /r "$INSTDIR\fr.lproj"
  RMDir /r "$INSTDIR\ar.lproj"
  RMDir /r "$INSTDIR\es.lproj"
  RMDir /r "$INSTDIR\ru.lproj"
  RMDir /r "$INSTDIR\pt.lproj"
  RMDir /r "$INSTDIR\sk.lproj"
  RMDir /r "$INSTDIR\uk.lproj"
  RMDir /r "$INSTDIR\sr.lproj"
  RMDir /r "$INSTDIR\tr.lproj"
  RMDir /r "$INSTDIR\he.lproj"
  RMDir /r "$INSTDIR\th.lproj"
  RMDir /r "$INSTDIR\pl.lproj"
  RMDir /r "$INSTDIR\id.lproj"

  ; v0.3.1's in-app updater invokes the NSIS installer with `/S` only (without `/R`),
  ; so Tauri's `.onInstSuccess` skips relaunching the app. When running silently
  ; right after migrating a legacy Genshin installation and `/R` was not passed,
  ; launch Kiseki as the desktop user so the upgrade visibly finishes.
  ${If} ${Silent}
  ${AndIf} $KisekiMigratedFromGenshin == "1"
    Push $R0
    Push $R1
    ${GetParameters} $R0
    ClearErrors
    ${GetOptions} $R0 "/R" $R1
    ${If} ${Errors}
      nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" ""
    ${EndIf}
    Pop $R1
    Pop $R0
  ${EndIf}
!macroend
