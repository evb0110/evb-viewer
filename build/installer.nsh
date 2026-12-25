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

; Inside a macro this would be the folder of the script that inserts it.
!define EVB_BUILD_FOLDER "${__FILEDIR__}"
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
; The record: Folder and Aside are the replacement under way, OldApp and NewApp
; the fingerprints of the two versions: the names and sizes of all shipped files,
; and the hash of the program. Setup also checks every file of its own version by
; hash, from a list made when it was built. Each value under Folders is a folder to
; clear, with the place its other files return to. Setup forgets a replacement
; and clears folders only when a version with one of these fingerprints is in
; place. In doubt everything stays.
;
; A version in another folder is removed by its own uninstaller. A value under
; Back, with the fingerprint, says that this version must return first: nothing in
; its folder is cleared, and every setup tries again, until it is proven in its
; place. Only an uninstaller that has succeeded takes the value away.
;
; Setup for all users runs with administrator rights, so it leaves the version of
; the person who started it alone. The record keeps the SID of that person, User,
; and a second setup, started by Windows Explorer with that person's own rights,
; removes the version. If that cannot run, the version stays complete, and the
; next setup for all users that this person starts tries again.
!define EVB_REPAIR_KEY "Software\${APP_GUID}-setup"
!define EVB_FOLDERS_KEY "${EVB_REPAIR_KEY}\Folders"
!define EVB_BACK_KEY "${EVB_REPAIR_KEY}\Back"
!define EVB_REPAIR_ENTRY "!${APP_GUID}-setup"
!define EVB_REPAIR_ARGUMENTS "--evb-repair --updated /S"
; Per user, but it repairs an installation for all users after the usual question.
!define EVB_ASK_ENTRY "${EVB_REPAIR_ENTRY}-all"
!define EVB_OWN_FOLDER "$PROGRAMFILES64\${APP_FILENAME}.setup-"
!define EVB_USER_MUTEX "${APP_GUID}-user"
; The Explorer command on pictures of the Electron app and the native one.
!define EVB_COMBINE_KEY "Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf"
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

; Forgets the new version if a file of it is missing or differs. The old folder
; and the repair then stay.
!macro evbVerifyPackage
  Push "$INSTDIR"
  Call evbCheckPackage
  Pop $R3
  ${if} $R3 != "true"
    DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" NewApp
  ${endIf}
!macroend

!macro evbPackageFile NAME SIZE HASH
  Push "${HASH}"
  Push "${SIZE}"
  Push "${NAME}"
  Call evbCheckFile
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

; Deletes a key without values and subkeys. /ifempty of NSIS looks only at the
; subkeys, and would delete the values.
!macro evbDropEmptyKey ROOT KEY
  Push $0
  EnumRegValue $0 ${ROOT} "${KEY}" 0
  ${if} $0 == ""
    DeleteRegKey /ifempty ${ROOT} "${KEY}"
  ${endIf}
  Pop $0
!macroend

; Sets $evbProven to "true" if the folder holds the complete old or new version.
!macro evbProve FOLDER
  StrCpy $evbProven "false"
  Push "${FOLDER}"
  Call evbFingerprint
  Pop $R3
  ${if} $R3 != ""
    ReadRegStr $R4 SHELL_CONTEXT "${EVB_REPAIR_KEY}" OldApp
    ${if} $R3 == $R4
      StrCpy $evbProven "true"
    ${endIf}
    ReadRegStr $R4 SHELL_CONTEXT "${EVB_REPAIR_KEY}" NewApp
    ${if} $R3 == $R4
      StrCpy $evbProven "true"
    ${endIf}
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
  DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" OldApp
  DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" NewApp
  DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" Setup
  ${if} $installMode == "all"
    DeleteRegValue HKCU "${EVB_RUN_ONCE}" "${EVB_ASK_ENTRY}"
  ${endIf}
  !insertmacro evbClearFolders
  ; Until here it tells which folder is cleared first, also after a cut.
  DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" Aside
  !ifndef BUILD_UNINSTALLER
    ; A repair cannot delete its own setup file. Windows does at the next start.
    !insertmacro evbOwnSetup $R3
    ${if} $R3 == "true"
      Delete /REBOOTOK "$EXEPATH"
      RMDir /REBOOTOK "$EXEDIR"
      SetRebootFlag false
    ${endIf}
  !endif
  !insertmacro evbDropEmptyKey SHELL_CONTEXT "${EVB_REPAIR_KEY}"
  !insertmacro evbFlushRegistry
!macroend

; Removes the Explorer command on pictures if it starts the app in FOLDER. The
; command of any other installation stays.
!macro evbRemoveCombine ROOT FOLDER
  StrCpy $R1 '"${FOLDER}\${APP_EXECUTABLE_FILENAME}"'
  StrLen $R2 $R1
  ReadRegStr $R0 ${ROOT} "${EVB_COMBINE_KEY}\command" ""
  StrCpy $R0 $R0 $R2
  ${if} $R0 == $R1
    DeleteRegKey ${ROOT} "${EVB_COMBINE_KEY}"
  ${endIf}
!macroend

; Is this the copy that setup made for a repair for all users?
!macro evbOwnSetup RESULT
  StrCpy ${RESULT} "false"
  ${if} $installMode == "all"
    StrLen $R4 "${EVB_OWN_FOLDER}"
    StrCpy $R4 $EXEDIR $R4
    ${if} $R4 == "${EVB_OWN_FOLDER}"
      ClearErrors
      ReadRegStr $R4 SHELL_CONTEXT "${EVB_FOLDERS_KEY}" "$EXEDIR"
      ${ifNot} ${errors}
        StrCpy ${RESULT} "true"
      ${endIf}
    ${endIf}
  ${endIf}
!macroend

; Sets VAR to "false" if somebody other than an administrator can replace PATH.
!macro evbProtect VAR PATH
  Push "${PATH}"
  Call evbProtected
  Pop $R3
  ${if} $R3 != "true"
    DetailPrint "Others can replace ${PATH}"
    StrCpy ${VAR} "false"
  ${endIf}
!macroend

; Belongs into customUnInstall. What the user removes must not come back.
!macro evbCancelRepair
  ${ifNot} ${isUpdated}
    !insertmacro evbForgetRepair
    DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" User
    !insertmacro evbDropEmptyKey SHELL_CONTEXT "${EVB_REPAIR_KEY}"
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
  !ifdef EVB_MEASURE
    Push "${NAME}"
    Call evbMeasure
  !else
    StrCmp $R0 "${NAME}" shipped
  !endif
!macroend

!macro evbClearFunctions UN
  ; Writes a file, and with it the NTFS log up to now, through to the disk. A
  ; virus scanner can hold a new file for a moment.
  Function ${UN}evbFlushFile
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
  ; the next setup. What the last setup set aside comes first: a file of an older
  ; folder must not take the name of the current one.
  Function ${UN}evbClearFolders
    Push $R0
    Push $R2
    Push $R3
    Push $R4
    Push $R5

    ReadRegStr $R4 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Aside
    StrCpy $R4 $R4 "" -8
    !ifndef BUILD_UNINSTALLER
      ${if} $R4 == ""
        StrCpy $R4 $evbSuffix
      ${endIf}
    !endif
    StrCpy $evbClearFirst "true"
    StrCpy $R2 0
    ${Do}
      EnumRegValue $R3 SHELL_CONTEXT "${EVB_FOLDERS_KEY}" $R2
      ${if} $R3 == ""
        ${if} $evbClearFirst == "false"
          ${ExitDo}
        ${endIf}
        StrCpy $evbClearFirst "false"
        StrCpy $R2 0
        ${Continue}
      ${endIf}
      IntOp $R2 $R2 + 1
      StrCpy $R0 $R3 "" -8
      StrCpy $R5 "false"
      ${if} $R0 == $R4
        StrCpy $R5 "true"
      ${endIf}
      ${if} $R3 != $EXEDIR
      ${andIf} $R5 == $evbClearFirst
        ReadRegStr $evbClearHome SHELL_CONTEXT "${EVB_FOLDERS_KEY}" "$R3"
        StrCpy $evbClearFrom $R3
        ReadRegStr $R0 SHELL_CONTEXT "${EVB_BACK_KEY}" "$R3"
        ${if} $R0 != ""
          !ifdef BUILD_UNINSTALLER
            StrCpy $R0 "stays"
          !else
            Push "$R3"
            Call evbGoBack
            Pop $R0
          !endif
        ${endIf}
        ${if} $R0 == ""
          StrCpy $R0 "$R3"
          !insertmacro evbFileType $R0
          ${if} $R0 == "folder"
            Push ""
            Call ${UN}evbClearFolder
            RMDir "$R3"
            StrCpy $R0 "$R3"
            !insertmacro evbFileType $R0
          ${endIf}
        ${endIf}
        ${if} $R0 == "none"
          ; The moves must reach the disk before the record goes. The place may
          ; have no app, so a new file beside it is written through.
          StrCpy $evbFlushed "true"
          ClearErrors
          GetTempFileName $R0 "$R3\.."
          ${if} ${errors}
            StrCpy $evbFlushed "false"
          ${else}
            Push "$R0"
            Call ${UN}evbFlushFile
            Delete "$R0"
          ${endIf}
          ${if} $evbFlushed == "true"
            DeleteRegValue SHELL_CONTEXT "${EVB_BACK_KEY}" "$R3"
            DeleteRegValue SHELL_CONTEXT "${EVB_FOLDERS_KEY}" "$R3"
            IntOp $R2 $R2 - 1
            StrCpy $R0 ""
          ${endIf}
        ${endIf}
        ${if} $R0 != ""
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
    !insertmacro evbDropEmptyKey SHELL_CONTEXT "${EVB_BACK_KEY}"
    !insertmacro evbDropEmptyKey SHELL_CONTEXT "${EVB_FOLDERS_KEY}"

    Pop $R5
    Pop $R4
    Pop $R3
    Pop $R2
    Pop $R0
  FunctionEnd
!macroend

!macro customHeader
  Var evbFlushed
  Var evbClearFrom
  Var evbClearHome
  Var evbClearFirst
  !ifndef BUILD_UNINSTALLER
    Var packageArch
    Var evbRepair
    Var evbSuffix
    Var evbProven
    Var evbHidden
    Var evbUnproven
    Var evbSetup
    Var evbStage
    Var evbAside
    Var evbOldFolder
    Var evbOldElsewhere
    Var evbUserFolder
    Var evbUser
    Var evbArmed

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

    ; Adds a shipped file in folder $R0 to the count $R1, and its name and size to
    ; the hash $R2.
    Function evbMeasure
      Exch $R3
      Push $R4
      Push $R5
      StrCpy $R4 $R3 1 -1
      ${if} $R4 != "\"
      ${andIf} ${FileExists} "$R0\$R3"
        IntOp $R1 $R1 + 1
        StrCpy $R5 "unreadable"
        ClearErrors
        FileOpen $R4 "$R0\$R3" r
        ${ifNot} ${errors}
          FileSeek $R4 0 END $R5
          FileClose $R4
        ${endIf}
        ${StdUtils.HashText} $R2 "SHA2-256" "$R2 $R3 $R5"
      ${endIf}
      Pop $R5
      Pop $R4
      Pop $R3
    FunctionEnd

    !ifdef APP_64
      !tempfile EVB_LIST
      !system 'node "${EVB_BUILD_FOLDER}/package-files.cjs" evbPackageFiles64 "${APP_64}" "${EVB_LIST}"' = 0
      !include "${EVB_LIST}"
      !delfile "${EVB_LIST}"
      !undef EVB_LIST
    !endif
    !ifdef APP_ARM64
      !tempfile EVB_LIST
      !system 'node "${EVB_BUILD_FOLDER}/package-files.cjs" evbPackageFilesARM64 "${APP_ARM64}" "${EVB_LIST}"' = 0
      !include "${EVB_LIST}"
      !delfile "${EVB_LIST}"
      !undef EVB_LIST
    !endif

    ; Takes name, size and hash of a file in folder $R0. Sets $R1 to "false" if it
    ; is missing or differs.
    Function evbCheckFile
      Exch $R2
      Exch
      Exch $R3
      Exch 2
      Exch $R4
      Push $R5
      Push $R6
      StrCpy $R6 ""
      ClearErrors
      FileOpen $R5 "$R0\$R2" r
      ${ifNot} ${errors}
        FileSeek $R5 0 END $R6
        FileClose $R5
      ${endIf}
      ${if} $R6 == $R3
        ${StdUtils.HashFile} $R6 "SHA2-256" "$R0\$R2"
      ${else}
        StrCpy $R6 ""
      ${endIf}
      ${if} $R6 != $R4
        DetailPrint "Not complete: $R2"
        StrCpy $R1 "false"
      ${endIf}
      Pop $R6
      Pop $R5
      Pop $R4
      Pop $R2
      Pop $R3
    FunctionEnd

    ; Takes a folder, returns "true" if it holds every file of this package.
    Function evbCheckPackage
      Exch $R0
      Push $R1
      StrCpy $R1 "false"
      !ifdef APP_64
        ${if} $packageArch == "64"
          StrCpy $R1 "true"
          !insertmacro evbPackageFiles64
        ${endIf}
      !endif
      !ifdef APP_ARM64
        ${if} $packageArch == "ARM64"
          StrCpy $R1 "true"
          !insertmacro evbPackageFilesARM64
        ${endIf}
      !endif
      StrCpy $R0 $R1
      Pop $R1
      Exch $R0
    FunctionEnd

    ; Turns an app folder into the count of its shipped files, a hash of their names
    ; and sizes and the hash of the program, or into "" without a readable program.
    Function evbFingerprint
      Exch $R0
      Push $R1
      Push $R2
      Push $R3
      Push $R4
      StrCpy $R3 ""
      ${if} $R0 != ""
      ${andIf} ${FileExists} "$R0\${APP_EXECUTABLE_FILENAME}"
        StrCpy $R1 0
        StrCpy $R2 ""
        !define EVB_MEASURE
        !insertmacro evbShippedNames
        !undef EVB_MEASURE
        ${StdUtils.HashFile} $R3 "SHA2-256" "$R0\${APP_EXECUTABLE_FILENAME}"
        StrLen $R4 $R3
        ${if} $R4 = 64
          StrCpy $R3 "$R1 $R2 $R3"
        ${else}
          StrCpy $R3 ""
        ${endIf}
      ${endIf}
      StrCpy $R0 $R3
      Pop $R4
      Pop $R3
      Pop $R2
      Pop $R1
      Exch $R0
    FunctionEnd

    ; Takes a folder that holds a version which must return to its place. Returns
    ; "none" if that version is proven there, or if nothing of it is left, "" if
    ; the folder can be cleared because another registered version has the place,
    ; and "stays" otherwise.
    Function evbGoBack
      Exch $R0
      Push $R1
      Push $R2
      Push $R3
      Push $R4
      Push $R5
      ReadRegStr $R1 SHELL_CONTEXT "${EVB_FOLDERS_KEY}" "$R0"
      ReadRegStr $R2 SHELL_CONTEXT "${EVB_BACK_KEY}" "$R0"
      ReadRegStr $R3 SHELL_CONTEXT "${INSTALL_REGISTRY_KEY}" InstallLocation
      StrCpy $R5 "stays"
      ${if} $R1 == ""
        Goto evbBackEnd
      ${endIf}
      ${if} ${FileExists} "$R0"
        ${if} $R3 == $R1
        ${andIf} ${FileExists} "$R1\${APP_EXECUTABLE_FILENAME}"
          StrCpy $R5 ""
          Goto evbBackEnd
        ${endIf}
        StrCpy $R4 0
        ${Do}
          ; Removes only an empty folder.
          RMDir "$R1"
          ${ifNot} ${FileExists} "$R1"
            Rename "$R0" "$R1"
          ${endIf}
          IntOp $R4 $R4 + 1
          ${ifNot} ${FileExists} "$R0"
          ${orIf} $R4 >= 5
            ${ExitDo}
          ${endIf}
          Sleep 1000
        ${Loop}
        ${if} ${FileExists} "$R0"
          Goto evbBackEnd
        ${endIf}
      ${endIf}

      ${ifNot} ${FileExists} "$R1\${APP_EXECUTABLE_FILENAME}"
        StrCpy $R5 "none"
        Goto evbBackEnd
      ${endIf}
      Push "$R1"
      Call evbFingerprint
      Pop $R4
      ${if} $R4 == $R2
      ${orIf} $R3 == $R1
        StrCpy $R5 "none"
      ${endIf}
      ; Cut during its removal: the registered folder was the empty one.
      ${ifNot} ${FileExists} "$R3\${APP_EXECUTABLE_FILENAME}"
        WriteRegStr SHELL_CONTEXT "${INSTALL_REGISTRY_KEY}" InstallLocation "$R1"
        ${if} $installMode == "all"
          WriteRegStr SHELL_CONTEXT "${UNINSTALL_REGISTRY_KEY}" UninstallString '"$R1\${UNINSTALL_FILENAME}" /allusers'
        ${else}
          WriteRegStr SHELL_CONTEXT "${UNINSTALL_REGISTRY_KEY}" UninstallString '"$R1\${UNINSTALL_FILENAME}" /currentuser'
        ${endIf}
      ${endIf}

      evbBackEnd:
      StrCpy $R0 $R5
      Pop $R5
      Pop $R4
      Pop $R3
      Pop $R2
      Pop $R1
      Exch $R0
    FunctionEnd

    ; evbRemoveOther reads the result of the uninstaller itself.
    !pragma warning disable 6010

    ; Takes a pointer to a SID, returns "true" for SYSTEM, Administrators and
    ; TrustedInstaller.
    Function evbTrusted
      Exch $R0
      System::Call 'advapi32::ConvertSidToStringSid(p R0, *t .R0) i'
      ${if} $R0 == "S-1-5-18"
      ${orIf} $R0 == "S-1-5-32-544"
      ${orIf} $R0 == "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"
        StrCpy $R0 "true"
      ${else}
        StrCpy $R0 "false"
      ${endIf}
      Exch $R0
    FunctionEnd

    ; Takes a path, returns where it really is, or "" if it does not exist.
    Function evbRealPath
      Exch $R0
      Push $R1
      Push $R2
      System::Call 'kernel32::CreateFile(t R0, i 0, i 7, p 0, i 3, i 0x02000000, p 0) p .R1'
      StrCpy $R0 ""
      ${if} $R1 != -1
        System::Call 'kernel32::GetFinalPathNameByHandle(p R1, t .R0, i ${NSIS_MAX_STRLEN}, i 0) i .R2'
        System::Call 'kernel32::CloseHandle(p R1)'
        ${if} $R2 = 0
        ${orIf} $R2 >= ${NSIS_MAX_STRLEN}
          StrCpy $R0 ""
        ${endIf}
      ${endIf}
      StrCpy $R2 $R0 4
      ${if} $R2 == "\\?\"
        StrCpy $R0 $R0 "" 4
      ${endIf}
      Pop $R2
      Pop $R1
      Exch $R0
    FunctionEnd

    ; Takes a path, returns "true" if only administrators can change it and every
    ; folder above it. What cannot be read, and a path through a link, is "false".
    Function evbProtected
      Exch $R0
      Push $R1
      Push $R2
      Push $R3
      Push $R4
      Push $R5
      Push $R6
      Push $R7
      Push $R8
      Push $R9

      StrCpy $R9 "false"
      Push $R0
      Call evbRealPath
      Pop $R1
      ${if} $R1 != ""
      ${andIf} $R1 == $R0
        StrCpy $R9 "true"
      ${endIf}
      ${DoWhile} $R9 == "true"
        ; Owner and list of rights of a file object.
        StrCpy $R9 "false"
        System::Call 'advapi32::GetNamedSecurityInfo(t R0, i 1, i 5, *p .R1, p 0, *p .R2, p 0, *p .R3) i .R4'
        ${if} $R4 != 0
          ${ExitDo}
        ${endIf}
        Push $R1
        Call evbTrusted
        Pop $R1
        ; Without a list, everybody has every right.
        ${if} $R2 != 0
          StrCpy $R9 $R1
          System::Call '*$R2(&i2, &i2, &i2 .R5)'
        ${else}
          StrCpy $R5 0
        ${endIf}
        StrCpy $R6 0
        ${DoWhile} $R6 < $R5
          System::Call 'advapi32::GetAce(p R2, i R6, *p .R7) i .R4'
          ${if} $R4 = 0
            StrCpy $R9 "false"
            ${ExitDo}
          ${endIf}
          System::Call '*$R7(&i1 .R4, &i1 .R8, &i2, i .R1)'
          ; Skipped: 1 forbids something, and flag 8 is only for what is inside.
          IntOp $R8 $R8 & 8
          ${if} $R4 != 1
          ${andIf} $R8 = 0
            ; Every right to write, delete or take over. Windows lets everybody
            ; create a folder (4) in the root of a drive, which replaces nothing.
            StrLen $R8 $R0
            ${if} $R8 = 3
              IntOp $R1 $R1 & 0x500D0152
            ${else}
              IntOp $R1 $R1 & 0x500D0156
            ${endIf}
            ${if} $R4 != 0
              StrCpy $R9 "false"
            ${elseif} $R1 != 0
              IntOp $R7 $R7 + 8
              Push $R7
              Call evbTrusted
              Pop $R1
              ${if} $R1 != "true"
                StrCpy $R9 "false"
              ${endIf}
            ${endIf}
          ${endIf}
          IntOp $R6 $R6 + 1
        ${Loop}
        System::Call 'kernel32::LocalFree(p R3)'

        StrLen $R8 $R0
        ${if} $R8 <= 3
          ${ExitDo}
        ${endIf}
        Push $R0
        Call GetFileParent
        Pop $R0
        StrLen $R8 $R0
        ${if} $R8 = 2
          StrCpy $R0 "$R0\"
        ${endIf}
      ${Loop}
      StrCpy $R0 $R9

      Pop $R9
      Pop $R8
      Pop $R7
      Pop $R6
      Pop $R5
      Pop $R4
      Pop $R3
      Pop $R2
      Pop $R1
      Exch $R0
    FunctionEnd

    ; Sets $evbArmed to "false" if others can change a folder that a repair clears
    ; or moves files back to, or the uninstaller it would run.
    Function evbProtectRecord
      Push $R0
      Push $R1
      Push $R2
      Push $R3
      ReadRegStr $R1 SHELL_CONTEXT "${INSTALL_REGISTRY_KEY}" InstallLocation
      ${if} ${FileExists} "$R1\${UNINSTALL_FILENAME}"
        !insertmacro evbProtect $evbArmed "$R1\${UNINSTALL_FILENAME}"
      ${endIf}
      StrCpy $R0 0
      ${Do}
        EnumRegValue $R1 SHELL_CONTEXT "${EVB_FOLDERS_KEY}" $R0
        ${if} $R1 == ""
          ${ExitDo}
        ${endIf}
        IntOp $R0 $R0 + 1
        ReadRegStr $R2 SHELL_CONTEXT "${EVB_FOLDERS_KEY}" "$R1"
        ${if} ${FileExists} "$R1\*.*"
          !insertmacro evbProtect $evbArmed "$R1"
          ${if} $R2 != ""
          ${andIf} ${FileExists} "$R2\*.*"
            !insertmacro evbProtect $evbArmed "$R2"
          ${endIf}
        ${endIf}
      ${Loop}
      Pop $R3
      Pop $R2
      Pop $R1
      Pop $R0
    FunctionEnd

    ; Returns the SID of the user this setup runs as, and above it on the stack
    ; "false" if these are the rights of an ordinary user. An administrator without
    ; a question (UAC off, the built-in account, a service) and doubt are "true".
    Function evbOwnSid
      Push $R0
      Push $R1
      Push $R2
      Push $R3
      Push $R4
      StrCpy $R1 ""
      StrCpy $R4 "true"
      System::Call 'advapi32::OpenProcessToken(p -1, i 8, *p .R0) i .R2'
      ${if} $R2 != 0
        ; 20: whether the token is elevated.
        System::Call 'advapi32::GetTokenInformation(p R0, i 20, *i .R3, i 4, *i .R1) i .R2'
        System::Call 'shell32::IsUserAnAdmin() i .R1'
        ${if} $R2 != 0
        ${andIf} $R3 = 0
        ${andIf} $R1 = 0
          StrCpy $R4 "false"
        ${endIf}
        StrCpy $R1 ""
        System::Alloc 256
        Pop $R3
        System::Call 'advapi32::GetTokenInformation(p R0, i 1, p R3, i 256, *i 0) i .R2'
        ${if} $R2 != 0
          System::Call '*$R3(p .R2)'
          System::Call 'advapi32::ConvertSidToStringSid(p R2, *t .R1) i'
        ${endIf}
        System::Free $R3
        System::Call 'kernel32::CloseHandle(p R0)'
      ${endIf}
      StrCpy $R0 $R4
      StrCpy $R2 $R1
      Pop $R4
      Pop $R3
      Exch $R2
      Exch
      Pop $R1
      Exch
      Exch $R0
    FunctionEnd

    ; Returns the SID of the person at this computer, who started setup. Another
    ; administrator can have confirmed it. "" if Windows does not tell.
    Function evbPersonSid
      Push $R0
      Push $R1
      Push $R2
      Push $R3
      Push $R4
      StrCpy $R0 ""
      StrCpy $R1 ""
      System::Call 'wtsapi32::WTSQuerySessionInformation(p 0, i -1, i 5, *t .R0, *i .R2) i .R3'
      System::Call 'wtsapi32::WTSQuerySessionInformation(p 0, i -1, i 7, *t .R1, *i .R2) i .R4'
      ${if} $R3 = 0
      ${orIf} $R4 = 0
        StrCpy $R0 ""
      ${elseif} $R0 == ""
        ; Nobody signed in to this session, for example a service.
        Call evbOwnSid
        Pop $R1
        Pop $R0
      ${else}
        StrCpy $R1 "$R1\$R0"
        StrCpy $R0 ""
        System::Alloc 256
        Pop $R2
        System::Call 'advapi32::LookupAccountName(p 0, t R1, p R2, *i 256, t .R1, *i ${NSIS_MAX_STRLEN}, *i 0) i .R3'
        ${if} $R3 != 0
          System::Call 'advapi32::ConvertSidToStringSid(p R2, *t .R0) i'
        ${endIf}
        System::Free $R2
      ${endIf}
      Pop $R4
      Pop $R3
      Pop $R2
      Pop $R1
      Exch $R0
    FunctionEnd

    ; Removes the version of one user after a setup for all users. Runs as that
    ; user with that user's own rights. In doubt the version stays complete.
    Function evbRemoveUserVersion
      SetShellVarContext current
      StrCpy $installMode "CurrentUser"
      InitPluginsDir
      !insertmacro evbLeaveFolder

      ; Setup waits for this name. Windows removes it when this process ends.
      System::Call 'kernel32::CreateMutex(p 0, i 1, t "${EVB_USER_MUTEX}") p ?e'
      Pop $R0
      ${if} $R0 != 0
        Return
      ${endIf}

      Call evbOwnSid
      Pop $R0
      Pop $R1
      ReadRegStr $R2 HKLM "${EVB_REPAIR_KEY}" User
      ${if} $R0 != "false"
      ${orIf} $R1 == ""
      ${orIf} $R1 != $R2
        Return
      ${endIf}
      ${nsProcess::FindProcess} "${APP_EXECUTABLE_FILENAME}" $R0
      ${if} $R0 = 0
        Return
      ${endIf}
      ; A replacement of this version that is not finished comes first.
      ReadRegStr $R0 HKCU "${EVB_REPAIR_KEY}" Folder
      ${if} $R0 != ""
        Return
      ${endIf}
      ; After a cut during an earlier removal the version returns, and all starts
      ; again. After its uninstaller has succeeded only the files are left.
      Call evbClearFolders
      ReadRegStr $evbUserFolder HKCU "${INSTALL_REGISTRY_KEY}" InstallLocation
      !insertmacro evbTrimFolder $evbUserFolder
      ${if} $evbUserFolder == ""
        !insertmacro evbDropEmptyKey HKCU "${EVB_REPAIR_KEY}"
        Return
      ${endIf}

      ; The version for all users must be there, and not inside this folder.
      ReadRegStr $R0 HKLM "${INSTALL_REGISTRY_KEY}" InstallLocation
      ${ifNot} ${FileExists} "$R0\${APP_EXECUTABLE_FILENAME}"
        Return
      ${endIf}
      Push $R0
      Call evbRealPath
      Pop $R0
      Push $evbUserFolder
      Call evbRealPath
      Pop $R1
      ${if} $R0 == ""
      ${orIf} $R1 == ""
        Return
      ${endIf}
      StrLen $R2 "$R1\"
      StrCpy $R2 "$R0\" $R2
      ${if} $R2 == "$R1\"
        Return
      ${endIf}

      System::Call 'kernel32::GetTickCount() i .R0'
      IntFmt $evbSuffix "%08X" $R0
      !insertmacro evbRemoveOther HKCU HKEY_CURRENT_USER $evbUserFolder
      ${if} $evbHidden == "true"
        ; Its uninstaller knew only the empty folder.
        !insertmacro evbRemoveCombine HKCU "$evbUserFolder"
      ${endIf}
      !insertmacro evbFlushRegistry
      Call evbClearFolders
      !insertmacro evbDropEmptyKey HKCU "${EVB_REPAIR_KEY}"
    FunctionEnd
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

  StrCpy $evbRepair "false"
  ${GetParameters} $R2
  ClearErrors
  ${GetOptions} $R2 "--evb-repair" $R3
  ${ifNot} ${errors}
    StrCpy $evbRepair "true"
  ${endIf}

  ReadRegStr $R0 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Folder
  ReadRegStr $R1 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Aside
  !insertmacro evbOwnSetup $R2
  ${if} $evbRepair == "true"
  ${andIf} $R2 == "true"
    ; Windows started this without a question. That is right only as long as nobody
    ; else can have a hand in it. Otherwise the next setup finishes.
    StrCpy $evbArmed "true"
    ReadRegStr $R4 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Setup
    ${StdUtils.HashFile} $R3 "SHA2-256" "$EXEPATH"
    ${if} $R3 != $R4
      StrCpy $evbArmed "false"
    ${endIf}
    !insertmacro evbProtect $evbArmed "$EXEPATH"
    ${if} ${FileExists} "$R0\*.*"
      !insertmacro evbProtect $evbArmed "$R0"
    ${endIf}
    ${if} ${FileExists} "$R1\*.*"
      !insertmacro evbProtect $evbArmed "$R1"
    ${endIf}
    Call evbProtectRecord
    ${if} $evbArmed == "false"
      SetErrorLevel 2
      Quit
    ${endIf}
  ${endIf}

  ; Finish or undo what an interrupted setup has left.
  !insertmacro evbProve "$R0"
  ${if} $R0 != ""
  ${andIf} $R1 != ""
  ${andIf} $evbProven == "false"
  ${andIf} ${FileExists} "$R1\${APP_EXECUTABLE_FILENAME}"
    ; It was stopped between the two moves: the old version returns.
    StrCpy $R2 0
    ${Do}
      RMDir "$R0"
      ${if} ${FileExists} "$R0\*.*"
        ${ExitDo}
      ${endIf}
      Rename "$R1" "$R0"
      IntOp $R2 $R2 + 1
      ${ifNot} ${FileExists} "$R1\*.*"
      ${orIf} $R2 >= 15
        ${ExitDo}
      ${endIf}
      Sleep 1000
    ${Loop}
    !insertmacro evbProve "$R0"
  ${endIf}
  ; An unproven version in place: its record and every folder stay until the new
  ; one is proven.
  ${if} $R0 == ""
    StrCpy $evbProven "true"
  ${endIf}
  ${if} $evbProven == "true"
    !insertmacro evbClearFolders
  ${endIf}
  StrCpy $evbUnproven "false"
  ${if} $evbProven == "false"
    StrCpy $evbUnproven "true"
  ${endIf}

  ${if} $evbRepair == "true"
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
  ; Who started this setup, and does this person have a version of their own? A
  ; repair can run for somebody else and keeps the record.
  StrCpy $evbUser ""
  StrCpy $evbUserFolder ""
  ${if} $installMode == "all"
    ReadRegStr $evbUser SHELL_CONTEXT "${EVB_REPAIR_KEY}" User
    ${if} $evbRepair == "false"
      Call evbPersonSid
      Pop $R0
      ${if} $R0 != ""
        ReadRegStr $evbUserFolder HKU "$R0\${INSTALL_REGISTRY_KEY}" InstallLocation
        EnumRegValue $R1 HKU "$R0\${EVB_FOLDERS_KEY}" 0
        ${if} $evbUserFolder != ""
        ${orIf} $R1 != ""
          StrCpy $evbUser $R0
        ${elseif} $evbUser == $R0
          StrCpy $evbUser ""
        ${endIf}
      ${endIf}
    ${endIf}
  ${endIf}

  !insertmacro evbTrimFolder $INSTDIR
  !insertmacro evbTrimFolder $evbOldFolder
  !insertmacro evbTrimFolder $evbUserFolder

  ; That version stays, so the one for all users gets another folder.
  ${if} $evbUserFolder != ""
    StrCpy $R0 "$INSTDIR"
    Push "$INSTDIR"
    Call evbRealPath
    Pop $R1
    ${if} $R1 != ""
      StrCpy $R0 $R1
    ${endIf}
    Push "$evbUserFolder"
    Call evbRealPath
    Pop $R1
    ${if} $R1 == ""
      StrCpy $R1 "$evbUserFolder"
    ${endIf}
    StrLen $R2 "$R1\"
    StrCpy $R3 "$R0\" $R2
    StrCpy $R2 "$INSTDIR\" $R2
    ${if} $R3 == "$R1\"
    ${orIf} $R2 == "$evbUserFolder\"
      StrCpy $INSTDIR "$PROGRAMFILES64\${APP_FILENAME}"
    ${endIf}
  ${endIf}

  ; The app never shares a folder with files of the user. It gets its own
  ; folder inside.
  evbChooseFolder:
  RMDir "$INSTDIR"
  ${if} ${FileExists} "$INSTDIR\*.*"
  ${andIf} $INSTDIR != $evbOldFolder
  ${andIfNot} ${FileExists} "$INSTDIR\${APP_EXECUTABLE_FILENAME}"
  ${andIfNot} ${FileExists} "$INSTDIR\${UNINSTALL_FILENAME}"
    StrCpy $INSTDIR "$INSTDIR\${APP_FILENAME}"
    Goto evbChooseFolder
  ${endIf}
  ; Nor can it live inside the folder of the version that is removed.
  !insertmacro evbLeaveOldFolder $evbOldFolder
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

; Windows ignores an entry of 260 characters or more.
!macro evbArm ROOT ENTRY FILE SCOPE
  StrCpy $R2 '"${FILE}" ${EVB_REPAIR_ARGUMENTS} ${SCOPE}'
  StrLen $R3 $R2
  ${if} $R3 >= 260
    GetFullPathName /SHORT $R2 "${FILE}"
    StrCpy $R2 '"$R2" ${EVB_REPAIR_ARGUMENTS} ${SCOPE}'
    StrLen $R3 $R2
  ${endIf}
  ${if} $R3 < 260
    WriteRegStr ${ROOT} "${EVB_RUN_ONCE}" "${ENTRY}" "$R2"
  ${endIf}
  ReadRegStr $R1 ${ROOT} "${EVB_RUN_ONCE}" "${ENTRY}"
  ${if} $R1 != $R2
    StrCpy $evbFlushed "false"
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
  ; What an earlier setup left unproven proves nothing now.
  StrCpy $R1 ""
  ${if} $evbUnproven == "false"
    Push "$INSTDIR"
    Call evbFingerprint
    Pop $R1
  ${endIf}
  !insertmacro evbRecord "${EVB_REPAIR_KEY}" OldApp "$R1"
  DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" NewApp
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
  ${if} $evbUser != ""
    !insertmacro evbRecord "${EVB_REPAIR_KEY}" User "$evbUser"
  ${elseif} $installMode == "all"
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
    ; A download keeps its mark, and Windows would ask about the copy.
    System::Call 'kernel32::DeleteFile(t "$evbSetup:Zone.Identifier")'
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
  Push "$evbStage"
  Call evbCheckPackage
  Pop $R0
  ${if} $R0 != "true"
    Goto evbUnpackFailed
  ${endIf}

  Push "$evbStage"
  Call evbFingerprint
  Pop $R1
  ${if} $R1 == ""
    Goto evbUnpackFailed
  ${endIf}
  !insertmacro evbRecord "${EVB_REPAIR_KEY}" NewApp "$R1"

  ; Without a repair on the disk, an installed version is not touched.
  ${if} $installMode == "all"
    ; Nothing starts with administrator rights by itself unless only administrators
    ; can replace the setup, the app and every folder above them.
    StrCpy $evbArmed "true"
    ${StdUtils.HashFile} $R1 "SHA2-256" "$EXEPATH"
    ${StdUtils.HashFile} $R2 "SHA2-256" "$evbSetup"
    StrLen $R3 $R1
    ${if} $R3 != 64
    ${orIf} $R1 != $R2
      StrCpy $evbArmed "false"
    ${endIf}
    !insertmacro evbRecord "${EVB_REPAIR_KEY}" Setup "$R1"
    !insertmacro evbProtect $evbArmed "$evbSetup"
    !insertmacro evbProtect $evbArmed "$evbStage\${UNINSTALL_FILENAME}"
    ${if} ${FileExists} "$INSTDIR\*.*"
      !insertmacro evbProtect $evbArmed "$INSTDIR"
    ${endIf}
    ${if} $evbOldFolder != ""
    ${andIf} ${FileExists} "$evbOldFolder\${UNINSTALL_FILENAME}"
      !insertmacro evbProtect $evbArmed "$evbOldFolder\${UNINSTALL_FILENAME}"
    ${endIf}
    Call evbProtectRecord
    ${if} $evbArmed == "true"
      !insertmacro evbArm SHELL_CONTEXT "${EVB_REPAIR_ENTRY}" "$evbSetup" "/allusers"
      DeleteRegValue HKCU "${EVB_RUN_ONCE}" "${EVB_ASK_ENTRY}"
    ${else}
      ; The record stays, and a setup finishes or undoes the change after the usual
      ; question. If the person at the computer is the one who confirmed, it starts
      ; at the next sign-in. The registry of anybody else is not changed.
      DeleteRegValue SHELL_CONTEXT "${EVB_RUN_ONCE}" "${EVB_REPAIR_ENTRY}"
      Call evbOwnSid
      Pop $R0
      Pop $R0
      Call evbPersonSid
      Pop $R1
      ${if} $R0 != ""
      ${andIf} $R0 == $R1
        !insertmacro evbArm HKCU "${EVB_ASK_ENTRY}" "$EXEPATH" "/allusers"
        !insertmacro evbFlushKey 0x80000001 "Software"
      ${endIf}
    ${endIf}
  ${else}
    !insertmacro evbArm SHELL_CONTEXT "${EVB_REPAIR_ENTRY}" "$evbSetup" "/currentuser"
  ${endIf}
  !insertmacro evbFlushRegistry
  ${if} $evbFlushed == "false"
  ${andIf} ${FileExists} "$INSTDIR\*.*"
    Goto evbNotArmed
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
  ; The record goes if the old version is proven in place, or if there was none.
  !insertmacro evbProve "$INSTDIR"
  ${if} $evbUnproven == "false"
  ${andIfNot} ${FileExists} "$INSTDIR"
  ${andIfNot} ${FileExists} "$evbAside"
    StrCpy $evbProven "true"
  ${endIf}
  ${if} $evbProven == "true"
    !insertmacro evbForgetRepair
  ${endIf}
  SetErrorLevel 2
  Quit

  evbMoved:
  !insertmacro evbFlushFile "$INSTDIR\${APP_EXECUTABLE_FILENAME}"
  !insertmacro evbVerifyPackage
  !insertmacro evbProve "$INSTDIR"
  ${if} $evbProven == "false"
    Goto evbStop
  ${endIf}

  ; The new version takes over the entries of the one it replaced in the same
  ; folder. The uninstaller of any other version removes its entries.
  ${if} $evbOldElsewhere == "true"
    StrCpy $keepShortcuts "false"
    !insertmacro evbRemoveOther SHELL_CONTEXT SHELL_CONTEXT $evbOldFolder
  ${endIf}
!macroend

; Removes a version in another folder. It moves aside, to be cleared like the
; replaced one, and its uninstaller removes its entries.
;
; An uninstaller up to 0.1.637 deletes everything in the registered folder, with
; the files of the user. It gets an empty one, and does not run if the registry
; does not prove that. Then, and if it fails, the version returns as it was. If it
; cannot return now, the record makes the next setup try again. evbClearFolders
; takes the record away.
; Sets $evbHidden to "true" if the version is removed.
!macro evbRemoveOther ROOT LONGROOT FOLDER
  StrCpy $evbHidden "false"
  StrCpy $R0 "${FOLDER}.old-$evbSuffix"
  ReadRegStr $R2 ${ROOT} "${UNINSTALL_REGISTRY_KEY}" UninstallString
  StrCpy $evbFlushed "true"
  ${ifNot} ${FileExists} "$R0"
    !insertmacro evbRecord "${EVB_FOLDERS_KEY}" "$R0" "${FOLDER}"
    Push "${FOLDER}"
    Call evbFingerprint
    Pop $R1
    ${if} $R1 == ""
      StrCpy $R1 "unknown"
    ${endIf}
    !insertmacro evbRecord "${EVB_BACK_KEY}" "$R0" "$R1"
    !insertmacro evbFlushRegistry
    ${if} $evbFlushed == "true"
      ClearErrors
      Rename "${FOLDER}" "$R0"
      ${ifNot} ${errors}
        CreateDirectory "$PLUGINSDIR\none"
        WriteRegStr ${ROOT} "${INSTALL_REGISTRY_KEY}" InstallLocation "$PLUGINSDIR\none"
        ClearErrors
        ReadRegStr $R1 ${ROOT} "${INSTALL_REGISTRY_KEY}" InstallLocation
        ${ifNot} ${errors}
        ${andIf} $R1 S== "$PLUGINSDIR\none"
        ${andIf} ${FileExists} "$PLUGINSDIR\none\*.*"
          StrCpy $evbHidden "true"
        ${endIf}
        ${if} $evbHidden == "true"
          WriteRegStr ${ROOT} "${UNINSTALL_REGISTRY_KEY}" UninstallString '"$R0\${UNINSTALL_FILENAME}"'
          Push $R0
          Push $R2
          Push "${LONGROOT}"
          Call uninstallOldVersion
          ${if} ${errors}
          ${orIf} $R0 != 0
            StrCpy $evbHidden "false"
          ${endIf}
          DetailPrint "Uninstaller of the old version: $R0"
          Pop $R2
          Pop $R0
          ReadRegStr $R1 ${ROOT} "${INSTALL_REGISTRY_KEY}" InstallLocation
          ${if} $evbHidden == "true"
          ${andIf} $R1 == "$PLUGINSDIR\none"
            DeleteRegKey ${ROOT} "${UNINSTALL_REGISTRY_KEY}"
            DeleteRegKey ${ROOT} "${INSTALL_REGISTRY_KEY}"
          ${endIf}
        ${endIf}
        ${if} $evbHidden == "true"
          DeleteRegValue ${ROOT} "${EVB_BACK_KEY}" "$R0"
        ${else}
          WriteRegStr ${ROOT} "${INSTALL_REGISTRY_KEY}" InstallLocation "${FOLDER}"
          WriteRegStr ${ROOT} "${UNINSTALL_REGISTRY_KEY}" UninstallString "$R2"
          Push "$R0"
          Call evbGoBack
          Pop $R1
        ${endIf}
      ${endIf}
    ${endIf}
  ${endIf}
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
  !insertmacro evbVerifyPackage
  !insertmacro evbProve "$INSTDIR"
  ${if} $evbFlushed == "true"
  ${andIf} $evbProven == "true"
    ${if} $evbUser != ""
    ${andIf} ${FileExists} "$evbSetup"
      ; Explorer starts it with the rights of the person at the computer. Before
      ; the desktop is there it runs with those of setup, and does nothing.
      ${StdUtils.ExecShellAsUser} $R0 "$evbSetup" "open" "--evb-user --updated /S"
      ; It takes a moment to start and must end before the app does.
      StrCpy $R1 0
      StrCpy $R2 "false"
      ${Do}
        System::Call 'kernel32::OpenMutex(i 0x100000, i 0, t "${EVB_USER_MUTEX}") p .R3 ?e'
        Pop $R4
        ${if} $R3 != 0
          System::Call 'kernel32::CloseHandle(p R3)'
        ${endIf}
        ; 2: there is no such name.
        ${if} $R3 != 0
        ${orIf} $R4 != 2
          StrCpy $R2 "true"
        ${elseif} $R2 == "true"
        ${orIf} $R1 >= 40
          ${ExitDo}
        ${endIf}
        IntOp $R1 $R1 + 1
        Sleep 250
      ${LoopUntil} $R1 > 720
      ReadRegStr $R0 HKU "$evbUser\${INSTALL_REGISTRY_KEY}" InstallLocation
      ReadRegStr $R1 HKU "$evbUser\Environment" "TEMP"
      ${if} $R0 == ""
      ${andIf} $R1 != ""
        DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" User
      ${endIf}
    ${endIf}
    !insertmacro evbForgetRepair
  ${endIf}
!macroend

; Runs before setup decides on a scope or waits for another setup.
!macro preInit
  !ifndef BUILD_UNINSTALLER
    ${GetParameters} $R0
    ClearErrors
    ${GetOptions} $R0 "--evb-user" $R1
    ${ifNot} ${errors}
      ${if} ${RunningX64}
        SetRegView 64
      ${endIf}
      Call evbRemoveUserVersion
      !insertmacro quitSuccess
    ${endIf}
  !endif
!macroend

; Next shares the graceful shutdown check but never owns the Electron shell command.
; desktop/scripts/windows/stable.nsh brings the native app's own hooks.
!ifndef EVB_NATIVE
!macro customInit
  !insertmacro evbLeaveFolder
!macroend

!if "${APP_ID}" == "com.evb.viewer"
!macro customInstall
  WriteRegStr HKCU "${EVB_COMBINE_KEY}" "" "Combine into PDF with EVB Viewer"
  WriteRegStr HKCU "${EVB_COMBINE_KEY}" "Icon" "$INSTDIR\${APP_EXECUTABLE_FILENAME},0"
  WriteRegStr HKCU "${EVB_COMBINE_KEY}" "MultiSelectModel" "Player"
  WriteRegStr HKCU "${EVB_COMBINE_KEY}\command" "" '"$INSTDIR\${APP_EXECUTABLE_FILENAME}" %*'
!macroend

!macro customUnInstall
  !insertmacro evbCancelRepair
  !insertmacro evbRemoveCombine HKCU "$INSTDIR"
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
