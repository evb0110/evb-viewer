; electron-builder's default running-app check stops and eventually force-kills
; processes from the installation directory. EVB Viewer must finish its own
; save and worker shutdown pipeline, so upgrades wait or abort instead.
!macro customCheckAppRunning
  ; A customCheckAppRunning macro is expanded without electron-builder's
  ; private getProcessInfo.nsh include or process-id variable. Keep this macro
  ; self-contained and rely only on the public nsProcess plugin that the NSIS
  ; template always loads.
  StrCpy $R1 0

  evb_check_app_running:
    ${nsProcess::FindProcess} "${APP_EXECUTABLE_FILENAME}" $R0
    ${if} $R0 == 0
      ${if} ${isUpdated}
        IntOp $R1 $R1 + 1
        IntCmp $R1 30 evb_update_app_still_running 0 evb_update_app_still_running
        Sleep 1000
        Goto evb_check_app_running

        evb_update_app_still_running:
          Abort '"${PRODUCT_NAME}" did not finish shutting down. The update was not installed.'
      ${else}
        ${if} ${Silent}
          Abort 'Close "${PRODUCT_NAME}" before installing this update.'
        ${else}
          MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION \
            'Close "${PRODUCT_NAME}", then choose Retry. The installer will not force-close the app because it may still be saving documents.' \
            IDRETRY evb_check_app_running
          Quit
        ${endIf}
      ${endIf}
    ${endIf}
!macroend

!include "${__FILEDIR__}\shipped-names.nsh"

; Setup never leaves the computer without a complete app. It unpacks the new
; version beside the installed one, moves the old folder aside, moves the new one
; into its place and clears the old one last. Both folders have names that did
; not exist before, and are recorded before they are used.
;
; Only files and folders that a release has shipped are deleted, by their names.
; Anything else in an old folder belongs to the user and moves back to where it
; was. If it cannot, the old folder stays, in the record and in the log.
;
; Should a power cut stop this, an entry runs setup again at the next sign-in.
; Windows keeps an entry whose name starts with "!" until its command has ended,
; so a second cut is covered too.
;
; The record: Folder and Aside are the replacement under way. Each value under
; Folders is a folder to clear, with the place its other files return to.
!define EVB_REPAIR_KEY "Software\${APP_GUID}-setup"
!define EVB_FOLDERS_KEY "${EVB_REPAIR_KEY}\Folders"
!define EVB_REPAIR_ENTRY "!${APP_GUID}-setup"
!define EVB_REPAIR_ARGUMENTS "--evb-repair --updated /S"
!define EVB_RUN_ONCE "Software\Microsoft\Windows\CurrentVersion\RunOnce"

; Every failed flush sets $evbFlushed to "false". Setup then keeps the version or
; the repair it would have removed.
;
; In System::Call, "type source output" takes the output without a dot. The dot
; stands for a missing source: "*p 0 .R3" and "*p 0.R3" drop the result.
!macro evbFlushKey ROOT KEY
  ; 0x20119 reads the 64-bit view, which setup writes to on 64-bit Windows.
  System::Call 'advapi32::RegOpenKeyEx(p ${ROOT}, t "${KEY}", i 0, i 0x20119, *p .R3) i .R4'
  ${if} $R4 == 0
    System::Call 'advapi32::RegFlushKey(p R3) i .R4'
    System::Call 'advapi32::RegCloseKey(p R3)'
  ${endIf}
  ${if} $R4 != 0
    DetailPrint "Not written to the disk: ${KEY} ($R4)"
    StrCpy $evbFlushed "false"
  ${endIf}
!macroend

; Flushing a root key itself need not reach the file that holds its subkeys.
!macro evbFlushRegistry
  ${if} $installMode == "all"
    !insertmacro evbFlushKey 0x80000002 "Software"
  ${else}
    !insertmacro evbFlushKey 0x80000001 "Software"
    !insertmacro evbFlushKey 0x80000001 "Software\Classes"
  ${endIf}
!macroend

!macro evbFlushFile FILE
  Push "${FILE}"
  Call evbFlushFile
!macroend

; A value that does not read back counts as not written.
!macro evbRecord KEY NAME VALUE
  WriteRegStr SHELL_CONTEXT "${KEY}" "${NAME}" "${VALUE}"
  ClearErrors
  ReadRegStr $R3 SHELL_CONTEXT "${KEY}" "${NAME}"
  ${if} ${errors}
  ${orIf} $R3 S!= "${VALUE}"
    DetailPrint "Not recorded: ${NAME}"
    StrCpy $evbFlushed "false"
  ${endIf}
!macroend

!macro evbClearFolders
  !ifdef BUILD_UNINSTALLER
    Call un.evbClearFolders
  !else
    Call evbClearFolders
  !endif
!macroend

!macro evbForgetRepair
  DeleteRegValue SHELL_CONTEXT "${EVB_RUN_ONCE}" "${EVB_REPAIR_ENTRY}"
  DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" Folder
  DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" Aside
  ${if} $installMode == "all"
    ReadRegStr $R3 SHELL_CONTEXT "${EVB_REPAIR_KEY}" User
    ReadRegStr $R4 HKCU "${EVB_REPAIR_KEY}" User
    ${if} $R3 == $R4
      DeleteRegValue HKCU "${EVB_REPAIR_KEY}" User
      DeleteRegKey /ifempty HKCU "${EVB_REPAIR_KEY}"
    ${endIf}
    DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" User
  ${endIf}
  !insertmacro evbClearFolders
  !ifndef BUILD_UNINSTALLER
    ; A repair cannot delete its own setup file. Windows does at the next start.
    !insertmacro evbOwnSetup $R3
    ${if} $R3 == "true"
      Delete /REBOOTOK "$EXEPATH"
      RMDir /REBOOTOK "$EXEDIR"
      SetRebootFlag false
    ${endIf}
  !endif
  DeleteRegKey /ifempty SHELL_CONTEXT "${EVB_REPAIR_KEY}"
  !insertmacro evbFlushRegistry
!macroend

; Is this the copy that setup made for a repair for all users?
!macro evbOwnSetup RESULT
  StrCpy ${RESULT} "false"
  ${if} $installMode == "all"
    ClearErrors
    ReadRegStr $R4 SHELL_CONTEXT "${EVB_FOLDERS_KEY}" "$EXEDIR"
    ${ifNot} ${errors}
      StrCpy ${RESULT} "true"
    ${endIf}
  ${endIf}
!macroend

; Belongs into customUnInstall. What the user removes must not come back.
!macro evbCancelRepair
  ${ifNot} ${isUpdated}
    !insertmacro evbForgetRepair
  ${endIf}
!macroend

; Belongs into customInit. The folder an app was started from is the current
; folder of its setup, and Windows does not rename a current folder. This also
; covers the instance that waits for the elevated one.
!macro evbLeaveFolder
  SetOutPath $TEMP
!macroend

; Turns a path into "folder", "file", "link" or "none". What cannot be read, for
; example without permission, is a link: nobody may look inside or delete it.
!macro evbFileType VAR
  Push $0
  Push $1
  StrCpy $0 ${VAR}
  System::Call 'kernel32::GetFileAttributes(t r0) i .r1 ?e'
  Pop $0
  ${if} $1 == -1
    ${if} $0 == 2
    ${orIf} $0 == 3
      StrCpy $0 "none"
    ${else}
      StrCpy $0 "link"
    ${endIf}
  ${else}
    IntOp $0 $1 & 0x400
    IntOp $1 $1 & 0x10
    ${if} $0 != 0
      StrCpy $0 "link"
    ${elseif} $1 != 0
      StrCpy $0 "folder"
    ${else}
      StrCpy $0 "file"
    ${endIf}
  ${endIf}
  Pop $1
  Exch $0
  Pop ${VAR}
!macroend

!macro evbShippedName NAME
  StrCmp $R0 "${NAME}" shipped
!macroend

!macro evbClearFunctions UN
  ; Takes a path inside an app folder, returns "true" or "false".
  Function ${UN}evbIsShipped
    Exch $R0
    !insertmacro evbShippedNames
    StrCpy $R0 "false"
    Goto done
    shipped:
    StrCpy $R0 "true"
    done:
    Exch $R0
  FunctionEnd

  ; Deletes what was shipped from $evbClearFrom and moves the rest to the same
  ; place in $evbClearHome. Without a home the rest stays. Takes the folder
  ; inside, "" or with a backslash at its end. Nothing is overwritten: Rename
  ; fails if the name is taken.
  Function ${UN}evbClearFolder
    Exch $R0
    Push $R1
    Push $R2
    Push $R3
    Push $R4
    Push $R5

    FindFirst $R1 $R2 "$evbClearFrom\$R0*.*"
    ${DoWhile} $R2 != ""
      ${if} $R2 != "."
      ${andIf} $R2 != ".."
        StrCpy $R3 "$R0$R2"
        StrCpy $R5 "$evbClearFrom\$R3"
        !insertmacro evbFileType $R5
        ; A folder has a backslash in the list, and a link is never ours.
        StrCpy $R4 "false"
        ${if} $R5 != "link"
          ${if} $R5 == "folder"
            Push "$R3\"
          ${else}
            Push "$R3"
          ${endIf}
          Call ${UN}evbIsShipped
          Pop $R4
        ${endIf}

        ${if} $R4 == "true"
        ${andIf} $R5 == "file"
          Delete "$evbClearFrom\$R3"
        ${elseif} $R4 == "false"
        ${andIf} $evbClearHome != ""
          CreateDirectory "$evbClearHome\$R0"
          ClearErrors
          Rename "$evbClearFrom\$R3" "$evbClearHome\$R3"
          ${if} ${errors}
          ${andIf} $R5 == "folder"
            ; Both places can have this folder.
            StrCpy $R5 "$evbClearHome\$R3"
            !insertmacro evbFileType $R5
            StrCpy $R4 "true"
          ${endIf}
        ${endIf}
        ${if} $R4 == "true"
        ${andIf} $R5 == "folder"
          Push "$R3\"
          Call ${UN}evbClearFolder
          RMDir "$evbClearFrom\$R3"
        ${endIf}
      ${endIf}
      FindNext $R1 $R2
    ${Loop}
    FindClose $R1

    Pop $R5
    Pop $R4
    Pop $R3
    Pop $R2
    Pop $R1
    Pop $R0
  FunctionEnd

  ; Clears every recorded folder. One that is still there keeps its record for
  ; the next setup.
  Function ${UN}evbClearFolders
    Push $R0
    Push $R1
    Push $R2
    Push $R3

    ; The only complete version is the one that still has to return.
    ReadRegStr $R0 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Folder
    ReadRegStr $R1 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Aside
    ${if} $R0 == ""
    ${orIf} ${FileExists} "$R0\${APP_EXECUTABLE_FILENAME}"
      StrCpy $R1 ""
    ${endIf}

    StrCpy $R2 0
    ${Do}
      EnumRegValue $R3 SHELL_CONTEXT "${EVB_FOLDERS_KEY}" $R2
      ${if} $R3 == ""
        ${ExitDo}
      ${endIf}
      IntOp $R2 $R2 + 1
      ${if} $R3 != $R1
      ${andIf} $R3 != $EXEDIR
        ReadRegStr $evbClearHome SHELL_CONTEXT "${EVB_FOLDERS_KEY}" "$R3"
        StrCpy $evbClearFrom $R3
        StrCpy $R0 "$R3"
        !insertmacro evbFileType $R0
        ${if} $R0 == "folder"
          Push ""
          Call ${UN}evbClearFolder
          RMDir "$R3"
          StrCpy $R0 "$R3"
          !insertmacro evbFileType $R0
        ${endIf}
        ${if} $R0 == "none"
          ; The moves must reach the disk before the record goes.
          !ifndef BUILD_UNINSTALLER
            ${if} ${FileExists} "$evbClearHome\${APP_EXECUTABLE_FILENAME}"
              !insertmacro evbFlushFile "$evbClearHome\${APP_EXECUTABLE_FILENAME}"
            ${endIf}
          !endif
          DeleteRegValue SHELL_CONTEXT "${EVB_FOLDERS_KEY}" "$R3"
          IntOp $R2 $R2 - 1
        ${else}
          DetailPrint "Kept: $R3"
          ClearErrors
          FileOpen $R0 "$TEMP\${APP_FILENAME}-setup.log" a
          ${ifNot} ${errors}
            FileSeek $R0 0 END
            FileWriteUTF16LE /BOM $R0 "${VERSION} kept $R3$\r$\n"
            FileClose $R0
          ${endIf}
        ${endIf}
      ${endIf}
    ${Loop}
    DeleteRegKey /ifempty SHELL_CONTEXT "${EVB_FOLDERS_KEY}"

    Pop $R3
    Pop $R2
    Pop $R1
    Pop $R0
  FunctionEnd
!macroend

!macro customHeader
  Var evbFlushed
  Var evbClearFrom
  Var evbClearHome
  !ifndef BUILD_UNINSTALLER
    Var packageArch
    Var evbRepair
    Var evbSuffix
    Var evbSetup
    Var evbStage
    Var evbAside
    Var evbOldFolder
    Var evbOldElsewhere
    Var evbUserFolder
    Var evbUserReplaced

    ; Writes a file, and with it the NTFS log up to now, through to the disk. A
    ; virus scanner can hold a new file for a moment.
    Function evbFlushFile
      Exch $R0
      Push $R1
      Push $R2
      Push $R3

      StrCpy $R1 0
      ${Do}
        System::Call 'kernel32::CreateFile(t R0, i 0x40000000, i 7, p 0, i 3, i 0, p 0) p .R3'
        ${if} $R3 != -1
          System::Call 'kernel32::FlushFileBuffers(p R3) i .R2'
          System::Call 'kernel32::CloseHandle(p R3)'
          ${if} $R2 != 0
            ${ExitDo}
          ${endIf}
        ${endIf}
        IntOp $R1 $R1 + 1
        ${if} $R1 >= 10
          DetailPrint "Not written to the disk: $R0"
          StrCpy $evbFlushed "false"
          ${ExitDo}
        ${endIf}
        Sleep 500
      ${Loop}

      Pop $R3
      Pop $R2
      Pop $R1
      Pop $R0
    FunctionEnd

    Function evbFlushFolder
      Exch $R0
      Push $R1
      Push $R2

      FindFirst $R1 $R2 "$R0\*.*"
      ${DoWhile} $R2 != ""
        ${if} $R2 != "."
        ${andIf} $R2 != ".."
          ${if} ${FileExists} "$R0\$R2\*.*"
            Push "$R0\$R2"
            Call evbFlushFolder
          ${else}
            !insertmacro evbFlushFile "$R0\$R2"
          ${endIf}
        ${endIf}
        FindNext $R1 $R2
      ${Loop}
      FindClose $R1

      Pop $R2
      Pop $R1
      Pop $R0
    FunctionEnd

    !insertmacro evbClearFunctions ""
  !else
    ; customRemoveFiles takes the place of two of electron-builder's functions.
    !pragma warning disable 6010
    !insertmacro evbClearFunctions "un."
  !endif
!macroend

; The uninstaller leaves the files of the user where they are. In an update, a
; busy program stops it before it has changed anything.
!macro customRemoveFiles
  !insertmacro evbLeaveFolder
  Delete "$INSTDIR\${APP_EXECUTABLE_FILENAME}"
  ${if} ${isUpdated}
  ${andIf} ${FileExists} "$INSTDIR\${APP_EXECUTABLE_FILENAME}"
    Abort `Can't delete "$INSTDIR\${APP_EXECUTABLE_FILENAME}".`
  ${endIf}
  StrCpy $evbClearFrom "$INSTDIR"
  StrCpy $evbClearHome ""
  Push ""
  Call un.evbClearFolder
  RMDir "$INSTDIR"
!macroend

; Runs once the scope is chosen and setup is elevated, because both read the
; installation folder again.
!macro customSectionStart
  !insertmacro evbLeaveFolder

  ; Finish or undo what an interrupted setup has left.
  ReadRegStr $R0 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Folder
  ReadRegStr $R1 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Aside
  ${if} $R0 != ""
  ${andIf} $R1 != ""
  ${andIfNot} ${FileExists} "$R0\${APP_EXECUTABLE_FILENAME}"
    ; It was stopped between the two moves: the old version returns.
    StrCpy $R2 0
    ${DoWhile} ${FileExists} "$R1\*.*"
      ${if} $R2 >= 15
        ${ExitDo}
      ${endIf}
      ${if} $R2 > 0
        Sleep 1000
      ${endIf}
      IntOp $R2 $R2 + 1
      RMDir "$R0"
      Rename "$R1" "$R0"
    ${Loop}
  ${endIf}
  !insertmacro evbClearFolders

  StrCpy $evbRepair "false"
  ${GetParameters} $R2
  ClearErrors
  ${GetOptions} $R2 "--evb-repair" $R3
  ${ifNot} ${errors}
    StrCpy $evbRepair "true"
    ; Without the app and without its moved folder, the user has removed it.
    ${ifNot} ${FileExists} "$R0\${APP_EXECUTABLE_FILENAME}"
      ${if} $R0 == ""
      ${orIf} $R1 == ""
      ${orIfNot} ${FileExists} "$R1\*.*"
        !insertmacro evbForgetRepair
        !insertmacro quitSuccess
      ${endIf}
    ${endIf}
    StrCpy $INSTDIR "$R0"
  ${endIf}

  ReadRegStr $evbOldFolder SHELL_CONTEXT "${INSTALL_REGISTRY_KEY}" InstallLocation
  ; Setup for all users also replaces the version of the current user. A repair
  ; can run for another administrator, whose own version is none of its business.
  ; The user of the interrupted setup has the same mark as its record.
  StrCpy $evbUserFolder ""
  ${if} $installMode == "all"
    ReadRegStr $R0 SHELL_CONTEXT "${EVB_REPAIR_KEY}" User
    ReadRegStr $R1 HKCU "${EVB_REPAIR_KEY}" User
    ${if} $R0 == ""
      StrCpy $R1 "another user"
    ${endIf}
    ${if} $evbRepair == "false"
    ${orIf} $R0 == $R1
      ReadRegStr $evbUserFolder HKCU "${INSTALL_REGISTRY_KEY}" InstallLocation
    ${endIf}
  ${endIf}

  !insertmacro evbTrimFolder $INSTDIR
  !insertmacro evbTrimFolder $evbOldFolder
  !insertmacro evbTrimFolder $evbUserFolder

  ; The app never shares a folder with files of the user. It gets its own
  ; folder inside.
  evbChooseFolder:
  RMDir "$INSTDIR"
  ${if} ${FileExists} "$INSTDIR\*.*"
  ${andIf} $INSTDIR != $evbOldFolder
  ${andIf} $INSTDIR != $evbUserFolder
  ${andIfNot} ${FileExists} "$INSTDIR\${APP_EXECUTABLE_FILENAME}"
  ${andIfNot} ${FileExists} "$INSTDIR\${UNINSTALL_FILENAME}"
    StrCpy $INSTDIR "$INSTDIR\${APP_FILENAME}"
    Goto evbChooseFolder
  ${endIf}
  ; Nor can it live inside the folder of the version that is removed.
  !insertmacro evbLeaveOldFolder $evbOldFolder
  !insertmacro evbLeaveOldFolder $evbUserFolder
!macroend

!macro evbTrimFolder FOLDER
  StrCpy $R2 "${FOLDER}" "" -1
  ${if} $R2 == "\"
    StrCpy ${FOLDER} "${FOLDER}" -1
  ${endIf}
!macroend

!macro evbLeaveOldFolder FOLDER
  ${if} ${FOLDER} != ""
    StrLen $R1 "${FOLDER}\"
    StrCpy $R2 "$INSTDIR" $R1
    ${if} $R2 == "${FOLDER}\"
      StrCpy $INSTDIR "${FOLDER}"
    ${endIf}
  ${endIf}
!macroend

; Runs instead of electron-builder's removal of the old version, which came
; before the new one was in place.
!macro customReplace
  evbChooseNames:
  System::Call 'kernel32::GetTickCount() i .R0'
  IntFmt $evbSuffix "%08X" $R0
  StrCpy $evbStage "$INSTDIR.new-$evbSuffix"
  StrCpy $evbAside "$INSTDIR.old-$evbSuffix"
  ${if} ${FileExists} "$evbStage"
  ${orIf} ${FileExists} "$evbAside"
    Sleep 50
    Goto evbChooseNames
  ${endIf}

  StrCpy $evbFlushed "true"
  !insertmacro evbRecord "${EVB_REPAIR_KEY}" Folder "$INSTDIR"
  !insertmacro evbRecord "${EVB_REPAIR_KEY}" Aside "$evbAside"
  !insertmacro evbRecord "${EVB_FOLDERS_KEY}" "$evbAside" "$INSTDIR"
  !insertmacro evbRecord "${EVB_FOLDERS_KEY}" "$evbStage" ""
  ; Windows starts a repair for all users with administrator rights and without a
  ; question. It must not start a file that others can replace, so setup copies
  ; itself to where only administrators can write. The clearing knows the name.
  StrCpy $evbSetup "$EXEPATH"
  !insertmacro evbOwnSetup $R0
  ${if} $installMode == "all"
  ${andIf} $R0 == "false"
    StrCpy $R2 "$PROGRAMFILES64\${APP_FILENAME}.setup-$evbSuffix"
    StrCpy $evbSetup "$R2\evb-update-launcher.exe"
    !insertmacro evbRecord "${EVB_FOLDERS_KEY}" "$R2" ""
  ${endIf}
  ${if} $evbUserFolder != ""
    !insertmacro evbRecord "${EVB_REPAIR_KEY}" User "$evbSuffix"
    WriteRegStr HKCU "${EVB_REPAIR_KEY}" User "$evbSuffix"
    !insertmacro evbFlushKey 0x80000001 "Software"
  ${elseif} $evbRepair == "false"
    DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" User
  ${endIf}
  !insertmacro evbFlushRegistry
  ${if} $evbFlushed == "false"
    Goto evbNotArmed
  ${endIf}

  ${if} $evbSetup != $EXEPATH
    ; Both calls fail if the name exists.
    System::Call 'kernel32::CreateDirectory(t R2, p 0) i .R0'
    ${if} $R0 = 0
      DeleteRegValue SHELL_CONTEXT "${EVB_FOLDERS_KEY}" "$R2"
      Goto evbNotArmed
    ${endIf}
    StrCpy $R1 "$evbSetup"
    System::Call 'kernel32::CopyFile(t "$EXEPATH", t R1, i 1) i .R0'
    ${if} $R0 = 0
      Goto evbNotArmed
    ${endIf}
    !insertmacro evbFlushFile "$evbSetup"
    ${if} $evbFlushed == "false"
      Goto evbNotArmed
    ${endIf}
  ${endIf}

  !ifdef COMPRESS
    SetCompress off
  !endif
  !insertmacro identify_package
  !insertmacro compute_files_for_current_arch
  !ifdef COMPRESS
    SetCompress "${COMPRESS}"
  !endif

  Push "$INSTDIR"
  Call GetFileParent
  Pop $R0
  CreateDirectory "$R0"
  ; Unlike CreateDirectory of NSIS, this fails if the folder exists.
  StrCpy $R1 "$evbStage"
  System::Call 'kernel32::CreateDirectory(t R1, p 0) i .R0'
  ${if} $R0 = 0
    DeleteRegValue SHELL_CONTEXT "${EVB_FOLDERS_KEY}" "$evbStage"
    Goto evbUnpackFailed
  ${endIf}
  SetOutPath "$evbStage"
  Nsis7z::Extract "$PLUGINSDIR\app-$packageArch.7z"
  !insertmacro evbLeaveFolder

  ; Nsis7z reports no error, for example on a full disk.
  SectionGetSize ${INSTALL_SECTION_ID} $R1
  ${GetSize} "$evbStage" "/S=0K" $R0 $R2 $R3
  IntOp $R0 $R0 + 1
  ${if} $R0 < $R1
    Goto evbUnpackFailed
  ${endIf}
  ClearErrors
  File "/oname=$evbStage\${UNINSTALL_FILENAME}" "${UNINSTALLER_OUT_FILE}"
  IfErrors evbUnpackFailed
  Push "$evbStage"
  Call evbFlushFolder
  ${if} $evbFlushed == "false"
    Goto evbUnpackFailed
  ${endIf}

  ; Without a repair on the disk, an installed version is not touched. Windows
  ; ignores an entry of 260 characters or more.
  StrCpy $R1 "/currentuser"
  ${if} $installMode == "all"
    StrCpy $R1 "/allusers"
  ${endIf}
  StrCpy $R2 '"$evbSetup" ${EVB_REPAIR_ARGUMENTS} $R1'
  StrLen $R3 $R2
  ${if} $R3 >= 260
    GetFullPathName /SHORT $R2 "$evbSetup"
    StrCpy $R2 '"$R2" ${EVB_REPAIR_ARGUMENTS} $R1'
    StrLen $R3 $R2
  ${endIf}
  ${if} $R3 < 260
    WriteRegStr SHELL_CONTEXT "${EVB_RUN_ONCE}" "${EVB_REPAIR_ENTRY}" "$R2"
  ${endIf}
  !insertmacro evbFlushRegistry
  ReadRegStr $R1 SHELL_CONTEXT "${EVB_RUN_ONCE}" "${EVB_REPAIR_ENTRY}"
  ${if} $R1 != $R2
  ${orIf} $evbFlushed == "false"
    ${if} ${FileExists} "$INSTDIR\*.*"
      Goto evbNotArmed
    ${endIf}
  ${endIf}

  StrCpy $R1 0
  evbMove:
  ClearErrors
  ${if} ${FileExists} "$INSTDIR\*.*"
    Rename "$INSTDIR" "$evbAside"
  ${endIf}
  ${ifNot} ${errors}
    ; Another spelling of the same folder has vanished with it.
    StrCpy $evbOldElsewhere "false"
    ${if} $evbOldFolder != ""
    ${andIf} ${FileExists} "$evbOldFolder\*.*"
      StrCpy $evbOldElsewhere "true"
    ${endIf}
    StrCpy $evbUserReplaced "true"
    ${if} $evbUserFolder != ""
    ${andIf} ${FileExists} "$evbUserFolder\*.*"
      StrCpy $evbUserReplaced "false"
    ${endIf}
    ClearErrors
    Rename "$evbStage" "$INSTDIR"
    IfErrors 0 evbMoved
    Rename "$evbAside" "$INSTDIR"
  ${endIf}
  ; A virus scanner can hold a file for a while.
  IntOp $R1 $R1 + 1
  ${if} $R1 < 15
    Sleep 1000
    Goto evbMove
  ${endIf}
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$(appCannotBeClosed)" /SD IDCANCEL IDRETRY evbMove
  Goto evbStop

  evbNotArmed:
  MessageBox MB_OK|MB_ICONEXCLAMATION "Setup could not prepare a repair in case of a power cut. The installed version was not changed." /SD IDOK
  Goto evbStop

  evbUnpackFailed:
  MessageBox MB_OK|MB_ICONEXCLAMATION "$(decompressionFailed)" /SD IDOK

  evbStop:
  ; If the old version could not return, its record and the entry must stay.
  ${if} ${FileExists} "$INSTDIR\*.*"
  ${orIfNot} ${FileExists} "$evbAside\*.*"
    !insertmacro evbForgetRepair
  ${endIf}
  SetErrorLevel 2
  Quit

  evbMoved:
  !insertmacro evbFlushFile "$INSTDIR\${APP_EXECUTABLE_FILENAME}"

  ; The new version takes over the entries of the one it replaced in the same
  ; folder. The uninstaller of any other version removes its entries.
  ${if} $evbOldElsewhere == "true"
    StrCpy $keepShortcuts "false"
    !insertmacro evbMoveOther SHELL_CONTEXT $evbOldFolder
    !insertmacro uninstallOldVersion SHELL_CONTEXT
    !insertmacro handleUninstallResult SHELL_CONTEXT
  ${endIf}
  ${if} $evbUserFolder != ""
    ${if} $evbUserReplaced == "true"
      !insertmacro evbHideFolder HKCU "$evbAside"
    ${else}
      !insertmacro evbMoveOther HKCU $evbUserFolder
    ${endIf}
    !insertmacro uninstallOldVersion HKEY_CURRENT_USER
    !insertmacro handleUninstallResult HKEY_CURRENT_USER
    ; Its uninstaller failed: no entry may point to a folder that is gone.
    ReadRegStr $R0 HKCU "${INSTALL_REGISTRY_KEY}" InstallLocation
    ${if} $R0 == "$PLUGINSDIR\none"
      ${if} $evbUserReplaced == "false"
      ${andIf} ${FileExists} "$evbUserFolder\${UNINSTALL_FILENAME}"
        WriteRegStr HKCU "${INSTALL_REGISTRY_KEY}" InstallLocation "$evbUserFolder"
      ${else}
        DeleteRegKey HKCU "${UNINSTALL_REGISTRY_KEY}"
        DeleteRegKey HKCU "${INSTALL_REGISTRY_KEY}"
      ${endIf}
    ${endIf}
  ${endIf}
!macroend

; An uninstaller up to 0.1.637 deletes everything in the registered folder, with
; the files of the user. It gets an empty one.
!macro evbHideFolder ROOT MOVED
  CreateDirectory "$PLUGINSDIR\none"
  WriteRegStr ${ROOT} "${INSTALL_REGISTRY_KEY}" InstallLocation "$PLUGINSDIR\none"
  ${if} ${FileExists} "${MOVED}\${UNINSTALL_FILENAME}"
    WriteRegStr ${ROOT} "${UNINSTALL_REGISTRY_KEY}" UninstallString '"${MOVED}\${UNINSTALL_FILENAME}"'
  ${endIf}
!macroend

; Moves a version in another folder aside, to be cleared like the replaced one.
; If that fails, its files stay.
!macro evbMoveOther ROOT FOLDER
  StrCpy $R0 "${FOLDER}.old-$evbSuffix"
  ${ifNot} ${FileExists} "$R0"
    StrCpy $evbFlushed "true"
    !insertmacro evbRecord "${EVB_FOLDERS_KEY}" "$R0" "${FOLDER}"
    !insertmacro evbFlushRegistry
    ${if} $evbFlushed == "true"
      Rename "${FOLDER}" "$R0"
    ${endIf}
  ${endIf}
  !insertmacro evbHideFolder ${ROOT} "$R0"
!macroend

; The new version is in place by now, so its setup goes on.
!macro customUnInstallCheck
  DetailPrint "Uninstaller of the old version: $R0"
!macroend
!macro customUnInstallCheckCurrentUser
  !insertmacro customUnInstallCheck
!macroend

; The record and the old version go only when everything they protect is on the
; disk. Otherwise the repair finishes at the next sign-in.
!macro customAfterReplace
  StrCpy $evbFlushed "true"
  !insertmacro evbFlushFile "$INSTDIR\${APP_EXECUTABLE_FILENAME}"
  !insertmacro evbFlushFile "$INSTDIR\${UNINSTALL_FILENAME}"
  ${if} ${FileExists} "$newStartMenuLink"
    !insertmacro evbFlushFile "$newStartMenuLink"
  ${endIf}
  ${if} ${FileExists} "$newDesktopLink"
    !insertmacro evbFlushFile "$newDesktopLink"
  ${endIf}
  ${if} $installMode == "all"
    !insertmacro evbFlushKey 0x80000002 "${UNINSTALL_REGISTRY_KEY}"
  ${else}
    !insertmacro evbFlushKey 0x80000001 "${UNINSTALL_REGISTRY_KEY}"
  ${endIf}
  !insertmacro evbFlushRegistry
  ${if} $evbFlushed == "true"
    !insertmacro evbForgetRepair
  ${endIf}
!macroend

; Next shares the graceful shutdown check but never owns the Electron shell command.
; desktop/scripts/windows/stable.nsh brings the native app's own hooks.
!ifndef EVB_NATIVE
!macro customInit
  !insertmacro evbLeaveFolder
!macroend

!if "${APP_ID}" == "com.evb.viewer"
!macro customInstall
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf" "" "Combine into PDF with EVB Viewer"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf" "Icon" "$INSTDIR\${APP_EXECUTABLE_FILENAME},0"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf" "MultiSelectModel" "Player"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf\command" "" '"$INSTDIR\${APP_EXECUTABLE_FILENAME}" %*'
!macroend

!macro customUnInstall
  !insertmacro evbCancelRepair
  DeleteRegKey HKCU "Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf"
!macroend
!else
; Next is offered under Open with and in Settings > Default apps. It never
; writes a type's default class, so Stable and other viewers keep theirs.
; The types match fileAssociations in electron-builder.yml.
!macro evbNextType ACTION EXT NAME
  !if "${ACTION}" == "add"
    WriteRegStr SHELL_CONTEXT "Software\Classes\EVBViewerNext.${EXT}" "" "${NAME}"
    WriteRegStr SHELL_CONTEXT "Software\Classes\EVBViewerNext.${EXT}\DefaultIcon" "" "$INSTDIR\${APP_EXECUTABLE_FILENAME},0"
    WriteRegStr SHELL_CONTEXT "Software\Classes\EVBViewerNext.${EXT}\shell\open\command" "" '"$INSTDIR\${APP_EXECUTABLE_FILENAME}" "%1"'
    WriteRegNone SHELL_CONTEXT "Software\Classes\.${EXT}\OpenWithProgids" "EVBViewerNext.${EXT}"
    WriteRegStr SHELL_CONTEXT "Software\${APP_ID}\Capabilities\FileAssociations" ".${EXT}" "EVBViewerNext.${EXT}"
  !else
    DeleteRegKey SHELL_CONTEXT "Software\Classes\EVBViewerNext.${EXT}"
    DeleteRegValue SHELL_CONTEXT "Software\Classes\.${EXT}\OpenWithProgids" "EVBViewerNext.${EXT}"
  !endif
!macroend

!macro evbNextTypes ACTION
  !insertmacro evbNextType ${ACTION} pdf "PDF Document"
  !insertmacro evbNextType ${ACTION} djvu "DjVu Document"
  !insertmacro evbNextType ${ACTION} djv "DjVu Document"
  !insertmacro evbNextType ${ACTION} jp2 "JPEG 2000 Image"
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, i 0, i 0)'
!macroend

!macro customInstall
  WriteRegStr SHELL_CONTEXT "Software\${APP_ID}\Capabilities" "ApplicationName" "${PRODUCT_NAME}"
  WriteRegStr SHELL_CONTEXT "Software\${APP_ID}\Capabilities" "ApplicationDescription" "${PRODUCT_NAME}"
  WriteRegStr SHELL_CONTEXT "Software\RegisteredApplications" "${PRODUCT_NAME}" "Software\${APP_ID}\Capabilities"
  !insertmacro evbNextTypes add
!macroend

!macro customUnInstall
  !insertmacro evbCancelRepair
  DeleteRegValue SHELL_CONTEXT "Software\RegisteredApplications" "${PRODUCT_NAME}"
  DeleteRegKey SHELL_CONTEXT "Software\${APP_ID}"
  !insertmacro evbNextTypes remove
!macroend
!endif
!endif
