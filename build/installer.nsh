; The app reads why its setup has failed. These two pass by themselves, so the
; version is offered again: ERROR_SHARING_VIOLATION and ERROR_DISK_FULL of Windows.
; Any other failure is 2.
!define EVB_IN_USE 32
!define EVB_DISK_FULL 112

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
    !ifdef BUILD_UNINSTALLER
      Call un.evbIsRunning
    !else
      Call evbIsRunning
    !endif
    Pop $R0
    !ifdef BUILD_UNINSTALLER
      ; It cannot delete a program that starts again and again.
      ${if} $R0 == "proxy"
        StrCpy $R0 "true"
      ${endIf}
    !endif
    ${if} $R0 == "true"
      ${if} ${isUpdated}
        IntOp $R1 $R1 + 1
        IntCmp $R1 30 evb_update_app_still_running 0 evb_update_app_still_running
        Sleep 1000
        Goto evb_check_app_running

        evb_update_app_still_running:
          !insertmacro evbGiveUp
          SetErrorLevel ${EVB_IN_USE}
          !insertmacro evbSayNotUpdated
          Abort '"${PRODUCT_NAME}" did not finish shutting down. The update was not installed.'
      ${else}
        ${if} ${Silent}
          !insertmacro evbGiveUp
          SetErrorLevel ${EVB_IN_USE}
          Abort 'Close "${PRODUCT_NAME}" before installing this update.'
        ${else}
          ; Setup does not end the app: it may still be saving documents.
          MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION \
            "$(appCannotBeClosed)$\r$\n$\r$\n$(evbElsewhere)" IDRETRY evb_check_app_running
          Quit
        ${endIf}
      ${endIf}
    ${endIf}
!macroend

; An update with a window ends on the page with the progress. The reason takes the
; place of the bar there: electron-builder turns the texts of that page off, and its
; line of text has room for one line only.
!macro evbSayNotUpdated
  ${ifNot} ${Silent}
    FindWindow $R0 "#32770" "" $HWNDPARENT
    GetDlgItem $R1 $R0 1004
    ShowWindow $R1 ${SW_HIDE}
    GetDlgItem $R1 $R0 1006
    System::Call '*(i, i, i, i) p .R2'
    System::Call 'user32::GetClientRect(p R1, p R2)'
    System::Call '*$R2(i, i, i .R3, i .R4)'
    System::Free $R2
    IntOp $R4 $R4 * 8
    ; The type of a text is in the lowest five bits of its style. This one does not
    ; wrap, and 0 does. -16: the style.
    System::Call 'user32::GetWindowLong(p R1, i -16) i .R2'
    IntOp $R2 $R2 & 0xFFFFFFE0
    System::Call 'user32::SetWindowLong(p R1, i -16, i R2)'
    ; 0x16: neither moved, nor raised, nor activated.
    System::Call 'user32::SetWindowPos(p R1, p 0, i 0, i 0, i R3, i R4, i 0x16)'
    SendMessage $R1 ${WM_SETTEXT} 0 "STR:$(evbNotUpdated)$\r$\n$\r$\n$(evbElsewhere)"
    ShowWindow $R1 ${SW_SHOW}
  ${endIf}
!macroend

; Inside a macro this would be the folder of the script that inserts it.
!define EVB_BUILD_FOLDER "${__FILEDIR__}"
!include "${__FILEDIR__}\shipped-names.nsh"
!include "Win\COM.nsh"

; Setup never leaves the computer without a complete app. It unpacks the new
; version beside the installed one, moves the old folder aside, moves the new one
; into its place and clears the old one last. Both folders have names that did
; not exist before, and are recorded before they are used.
;
; Only files and folders that a release has shipped are deleted, by their names.
; Anything else in an old folder belongs to the user and moves back to where it
; was. If it cannot, the old folder stays, in the record and in the log.
;
; Should a power cut stop this for one user, an entry runs setup again at the next
; sign-in. Windows keeps an entry whose name starts with "!" until its command has
; ended, so a second cut is covered too. It deletes the entry even if the command
; has given up, so a repair first writes the next one, under the other of two
; names. The fifth repair writes none. If a repair gives up and no other follows,
; it says so in a window, although it is silent, and names the setup to start: the
; record waits for it. For all users the entry would run with administrator rights
; without a question, so there is none: the record stays, and the next setup that
; somebody starts repairs first.
;
; The record: Folder and Aside are the replacement under way, OldApp and NewApp
; the fingerprints of the two versions: the names and sizes of all shipped files,
; and the hash of the program. Setup also checks every file of its own version by
; hash, from a list made when it was built. Only that check proves a new version,
; also after a cut: the fingerprint does not show a changed file of the same size.
; What could not be read when a fingerprint was recorded is listed behind it, between
; "|", with "*" for the hash of the program. It is unknown: the file must be there, and
; everything else must match. "?" before a name says that not even its presence could be
; read, so it is left out. That is enough for the old version to return, but not to
; clear a folder that is still set aside for it. Each value under Folders is a folder to
; clear, with the place its other files return to. Damaged is the fingerprint of a
; new version that was not complete in its place. The complete old one then
; returns at once, or with the next setup if a file is held, and with it what the
; list of Windows said of it: DisplayName and the three values like it. Setup forgets a replacement
; and clears folders only when a version with one of these fingerprints is in
; place. In doubt everything stays. If the complete old version cannot return, and the
; next setup fails too, Aside and OldApp still name it: the version in place then moves
; to a folder of another name. With Unsure, OldApp names a version that the setup before
; could not judge: it returns like any other, but it does not count as proven, so no
; folder is cleared for it.
;
; A version in another folder stays untouched until the new one has passed its last
; check. If it fails, the entries lead to that version again. Other is its folder,
; for a setup after a cut. It is removed by its own uninstaller, which also takes the
; entries of the new version, so these are written once more. A value under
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
!define EVB_REPAIR_TRIES 5
!define EVB_AGAIN_ENTRY "${EVB_REPAIR_ENTRY}-again"
; As long as the other one: where the first command has room, the second has too.
!define EVB_AGAIN_ARGUMENTS "--evb-repeat --updated /S"
; Earlier test builds wrote this one, and the entry above for all users.
!define EVB_ASK_ENTRY "${EVB_REPAIR_ENTRY}-all"
!define EVB_USER_MUTEX "${APP_GUID}-user"
; The Explorer command on pictures of the Electron app and the native one.
!define EVB_COMBINE_KEY "Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf"
!define EVB_RUN_ONCE "Software\Microsoft\Windows\CurrentVersion\RunOnce"

; Reads a value of the record of the other scope into $R1. For all users that is the
; record of the person at the computer, whose SID is in $R5, if there is one. $R2 is then
; "text", "none", or "unreadable": ReadRegStr says the same of the last two.
!define /math EVB_VALUE_BYTES ${NSIS_MAX_STRLEN} * 2
!macro evbReadOther NAME
  StrCpy $R2 2
  ; 0x10002: only a text, and from the 64-bit side, where SetRegView leads too.
  ${if} $installMode != "all"
    System::Call 'advapi32::RegGetValue(p 0x80000002, t "${EVB_REPAIR_KEY}", t "${NAME}", i 0x10002, p 0, t .R1, *i ${EVB_VALUE_BYTES}) i .R2'
  ${elseif} $R5 != ""
    System::Call 'advapi32::RegGetValue(p 0x80000003, t "$R5\${EVB_REPAIR_KEY}", t "${NAME}", i 0x10002, p 0, t .R1, *i ${EVB_VALUE_BYTES}) i .R2'
  ${else}
    ; Nobody can say whose record it is.
    StrCpy $R2 1
  ${endIf}
  ${if} $R2 == 0
    StrCpy $R2 "text"
  ${else}
    StrCpy $R1 ""
    ${if} $R2 = 2
    ${orIf} $R2 = 3
      StrCpy $R2 "none"
    ${else}
      StrCpy $R2 "unreadable"
    ${endIf}
  ${endIf}
!macroend

; Sets $evbId and $evbSince to the ones of a record. $evbIdState is "bound" if the Id
; belongs to it, "loose" if only the Since says so, else "none", and then $evbId is
; empty, or "unreadable".
!macro evbIdentify NAME READ
  Function ${NAME}
    Push $R0
    Push $R1
    Push $R2
    Push $R3
    Push $R4
    StrCpy $evbIdState "none"
    StrCpy $R0 "text"
    !insertmacro ${READ} Id
    StrCpy $evbId $R1
    !insertmacro evbNoteUnread
    !insertmacro ${READ} Since
    StrCpy $evbSince $R1
    !insertmacro evbNoteUnread
    !insertmacro ${READ} Whole
    StrCpy $R3 $R1
    !insertmacro evbNoteUnread
    !insertmacro ${READ} WholeId
    StrCpy $R4 $R1
    !insertmacro evbNoteUnread
    StrLen $R1 "$evbSince-"
    StrCpy $R1 $evbId $R1
    ${if} $evbSince == ""
    ${orIf} $R1 S!= "$evbSince-"
      StrCpy $evbId ""
    ${elseif} $R3 S== $evbId
      StrCpy $evbIdState "bound"
    ${elseif} $R3 != ""
    ${andIf} $R4 S== $evbId
      StrCpy $evbIdState "bound"
    ${else}
      StrCpy $evbIdState "loose"
    ${endIf}
    ${if} $evbIdState != "bound"
    ${andIf} $R0 == "unreadable"
      StrCpy $evbIdState "unreadable"
    ${endIf}
    Pop $R4
    Pop $R3
    Pop $R2
    Pop $R1
    Pop $R0
  FunctionEnd
!macroend
!macro evbNoteUnread
  ${if} $R2 == "unreadable"
    StrCpy $R0 $R2
  ${endIf}
!macroend
!macro evbReadOwn NAME
  StrCpy $R2 ""
  ReadRegStr $R1 SHELL_CONTEXT "${EVB_REPAIR_KEY}" "${NAME}"
!macroend

; Puts $R0, or nothing, in the place of the answer $R4. That one names a record that has
; gone or was replaced. If this is not on the disk, a cut can bring the record back: then
; the answer covers both, or stays. $R6 is the one that covers any record.
!macro evbPutAnswer
  ${if} $R4 != ""
  ${andIf} $R0 S!= $R4
    StrCpy $R1 $R4
    Push $evbFlushed
    StrCpy $evbFlushed "true"
    !insertmacro evbFlushOther
    ${if} $evbFlushed == "false"
      ${if} $R0 == ""
        StrCpy $R0 $R1
      ${else}
        StrCpy $R0 $R6
      ${endIf}
    ${endIf}
    Pop $evbFlushed
  ${endIf}
  ${if} $R0 == ""
    DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" Answer
  ${else}
    !insertmacro evbRecord "${EVB_REPAIR_KEY}" Answer "$R0"
  ${endIf}
!macroend

; Sets VAR to the answer that covers any record of the other scope. For all users it names
; the person in $R5: the next one at the computer says nothing about that record.
!macro evbAnyRecord VAR
  StrCpy ${VAR} "*"
  ${if} $installMode == "all"
    StrCpy ${VAR} "*$R5"
  ${endIf}
!macroend

; Writes the registry of the other scope to the disk. What it shows of a record that was
; deleted or replaced can be gone after a cut before that, and the old record is back.
!macro evbFlushOther
  ${if} $installMode == "all"
    !insertmacro evbFlushKey 0x80000003 "$R5\Software"
  ${else}
    !insertmacro evbFlushKey 0x80000002 "Software"
  ${endIf}
!macroend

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

; A virus scanner can hold a file of the new version for a moment, so it is not
; judged at the first look.
!macro evbAwaitPackage
  StrCpy $R4 0
  ${Do}
    Push "$INSTDIR"
    Call evbCheckPackage
    Pop $R3
    IntOp $R4 $R4 + 1
    ${if} $R3 == "true"
    ${orIf} $R4 >= 5
      ${ExitDo}
    ${endIf}
    Sleep 1000
  ${Loop}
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

!macro evbKeepEntry NAME
  ReadRegStr $R1 SHELL_CONTEXT "${UNINSTALL_REGISTRY_KEY}" "${NAME}"
  !insertmacro evbRecord "${EVB_REPAIR_KEY}" "${NAME}" "$R1"
!macroend

; An old version that was not registered has nothing to return.
!macro evbReturnEntry TYPE NAME
  ReadRegStr $R3 SHELL_CONTEXT "${EVB_REPAIR_KEY}" "${NAME}"
  ${if} $R3 != ""
    WriteReg${TYPE} SHELL_CONTEXT "${UNINSTALL_REGISTRY_KEY}" "${NAME}" "$R3"
  ${endIf}
!macroend

!macro evbReturnEntries
  !insertmacro evbReturnEntry Str DisplayName
  !insertmacro evbReturnEntry Str DisplayVersion
  !insertmacro evbReturnEntry Str DisplayIcon
  !insertmacro evbReturnEntry DWORD EstimatedSize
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
; The new one must pass the check of every file. The setup of another version
; cannot do that, so for it the new one stays unproven.
!macro evbProve FOLDER
  StrCpy $evbProven "false"
  ReadRegStr $R4 SHELL_CONTEXT "${EVB_REPAIR_KEY}" NewApp
  Push "${FOLDER}"
  Push "$R4"
  Call evbJudge
  Pop $R3
  ${if} $R3 == "same"
    Push "${FOLDER}"
    Call evbCheckPackage
    Pop $evbProven
  ${else}
    ReadRegStr $R4 SHELL_CONTEXT "${EVB_REPAIR_KEY}" OldApp
    Push "${FOLDER}"
    Push "$R4"
    Call evbJudge
    Pop $R3
    ${if} $R3 == "same"
      ReadRegStr $R3 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Unsure
      ${if} $R3 == ""
        StrCpy $evbProven "true"
      ${endIf}
      ; Something in it is unknown: a folder still set aside must not go for that.
      StrCpy $R4 $R4 1 -1
      ReadRegStr $R3 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Aside
      ${if} $R4 == "|"
      ${andIf} $R3 != ""
      ${andIf} ${FileExists} "$R3\*.*"
        StrCpy $evbProven "false"
      ${endIf}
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

!macro evbDropEntries ROOT PREFIX
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_RUN_ONCE}" "${EVB_REPAIR_ENTRY}"
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_RUN_ONCE}" "${EVB_AGAIN_ENTRY}"
!macroend

!macro evbForgetEntries
  !insertmacro evbDropEntries SHELL_CONTEXT ""
  ${if} $installMode == "all"
    DeleteRegValue HKCU "${EVB_RUN_ONCE}" "${EVB_ASK_ENTRY}"
    DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" Setup
  ${endIf}
!macroend

; What a record says of the app in its folder.
!macro evbForgetApp ROOT PREFIX
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_REPAIR_KEY}" Tries
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_REPAIR_KEY}" Folder
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_REPAIR_KEY}" OldApp
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_REPAIR_KEY}" Unsure
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_REPAIR_KEY}" NewApp
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_REPAIR_KEY}" Damaged
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_REPAIR_KEY}" DisplayName
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_REPAIR_KEY}" DisplayVersion
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_REPAIR_KEY}" DisplayIcon
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_REPAIR_KEY}" EstimatedSize
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_REPAIR_KEY}" Other
  ; Not before Folder: until that is gone, a proof of this record must count.
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_REPAIR_KEY}" Since
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_REPAIR_KEY}" Id
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_REPAIR_KEY}" Installer
!macroend

; A record is settled by its own Id, never by the clock, which can be set back. Id is the
; Since of the record, "-" and a random part. Whole holds the Id as long as nothing is
; proven, and then the folder of the proven version, with the Id in WholeId. A setup of
; 0.2.0 that begins again deletes Whole and leaves the Id, which then belongs to no
; record any more, even if that one has the same Since. WholeAt is for 0.2.0, which reads
; a time after Since as a proof.
;
; Answer is what this scope knows of the record of the other one: its Id if a version was
; proven in its folder since, or "?" and its Since if nobody can say. "*" is any record, and
; the one for all users adds whose. It is one value, so a cut leaves the old one or the new
; one. That a record is settled stays true, so the answer goes only once the record is
; certainly gone or replaced, and that is on the disk.
!macro evbSayProof
  Call evbIdentifyOwn
  ${if} $evbId != ""
    System::Int64Op $evbSince + 1
    Pop $R2
    !insertmacro evbRecord "${EVB_REPAIR_KEY}" WholeAt "$R2"
    !insertmacro evbRecord "${EVB_REPAIR_KEY}" WholeId "$evbId"
    !insertmacro evbRecord "${EVB_REPAIR_KEY}" Whole "$INSTDIR"
  ${endIf}
!macroend

; The version in the folder is not proven any more, or about to change. $evbId is the Id of
; the own record, or empty.
!macro evbWithdrawProof
  ${if} $evbId != ""
    !insertmacro evbRecord "${EVB_REPAIR_KEY}" Whole "$evbId"
  ${else}
    DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" Whole
  ${endIf}
  DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" WholeId
  DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" WholeAt
!macroend

!macro evbSayWhole
  !insertmacro evbSayProof
  Call evbSayAnswer
  !insertmacro evbFlushRegistry
!macroend

!macro evbForgetProof ROOT PREFIX
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_REPAIR_KEY}" WholeId
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_REPAIR_KEY}" WholeAt
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_REPAIR_KEY}" Whole
!macroend

!macro evbForgetWhole ROOT PREFIX
  !insertmacro evbForgetProof "${ROOT}" "${PREFIX}"
  DeleteRegValue ${ROOT} "${PREFIX}${EVB_REPAIR_KEY}" Answer
!macroend

!macro evbForgetRepair
  !insertmacro evbForgetEntries
  !insertmacro evbForgetApp SHELL_CONTEXT ""
  !insertmacro evbClearFolders
  ; Until here it tells which folder is cleared first, also after a cut.
  DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" Aside
  !insertmacro evbDropEmptyKey SHELL_CONTEXT "${EVB_REPAIR_KEY}"
  !insertmacro evbFlushRegistry
!macroend

; Before the own proof goes. If what it says of the record of the other scope cannot be
; written to the disk, setup ends here and has changed nothing.
!macro evbKeepOrStop
  Call evbKeepEvidence
  ${if} $evbKept == "false"
    ${if} $evbRepair == "false"
    ${andIf} $evbLast == "false"
      !insertmacro evbNotPrepared
    ${endIf}
    !insertmacro evbGiveUp
    SetErrorLevel 2
    Quit
  ${endIf}
!macroend

!macro evbNotPrepared
  MessageBox MB_OK|MB_ICONEXCLAMATION "Setup could not prepare a repair in case of a power cut. The installed version was not changed." /SD IDOK
!macroend

; For a record that no version of this setup settles. What the own proof says of the
; record of the other scope stays.
!macro evbDropRepair
  !insertmacro evbKeepOrStop
  !insertmacro evbForgetRepair
  !insertmacro evbForgetProof SHELL_CONTEXT ""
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

; Belongs into customUnInstall. What the user removes must not come back.
!macro evbCancelRepair
  ${ifNot} ${isUpdated}
    Call un.evbForgetSaid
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
  ; Returns "true" if the app runs, and "proxy" if a program starts an MCP proxy again
  ; as soon as it is ended. Its program is then held open, so that Windows starts no
  ; other one, until the last one is gone: setup moves the folder at once, before the
  ; next one is there. Another program, for example an assistant, can keep
  ; an MCP proxy running: the program of the app with one argument, and without a window
  ; or a document. The user cannot close it, so it is ended here, but only if nothing
  ; else of this name runs. desktop/src/assistant/proxy.rs knows the same two arguments.
  ; The handle that is judged is the one that is ended. What cannot be opened or read
  ; counts as the app.
  Function ${UN}evbIsRunning
    Push $0
    Push $1
    Push $2
    Push $3
    Push $4
    Push $5
    Push $6
    Push $7
    Push $8
    Push $9

    StrCpy $evbHold ""
    StrCpy $0 0
    ${Do}
      StrCpy $7 "false"
      !if "${UN}" == ""
        ; "true" if one that is no proxy runs from one of these folders, or if that
        ; cannot be found out.
        StrCpy $evbHere "false"
      !endif
      ${nsProcess::FindProcess} "${APP_EXECUTABLE_FILENAME}" $1
      ${if} $1 != 0
        ; 603: there is no such process. Every other answer (604 to 608) is a failed look.
        ${if} $1 != 603
          StrCpy $7 "true"
          !if "${UN}" == ""
            StrCpy $evbHere "true"
          !endif
        ${endIf}
        ${ExitDo}
      ${endIf}
      IntOp $0 $0 + 1

      StrCpy $7 "false"
      Push ""
      System::Call 'kernel32::CreateToolhelp32Snapshot(i 2, i 0) p .r1'
      System::Alloc 556
      Pop $2
      System::Call '*$2(i 556)'
      System::Call 'kernel32::Process32FirstW(p r1, p r2) i .r9'
      ${if} $9 = 0
        StrCpy $7 "true"
        !if "${UN}" == ""
          StrCpy $evbHere "true"
        !endif
      ${endIf}
      ${DoWhile} $9 <> 0
        System::Call '*$2(i, i, i .r3, i, i, i, i, i, i, &w260 .r4)'
        ${if} $4 == "${APP_EXECUTABLE_FILENAME}"
          ; To read, to end and to wait for.
          System::Call 'kernel32::OpenProcess(i 0x101001, i 0, i r3) p .r5'
          StrCpy $8 "false"
          ${if} $5 != 0
            StrCpy $6 ""
            System::Call 'kernel32::QueryFullProcessImageNameW(p r5, i 0, w .r6, *i ${NSIS_MAX_STRLEN})'
            !if "${UN}" == ""
              Push $6
              Call evbIsOurs
              Pop $8
            !else
              ${if} $6 == "$INSTDIR\${APP_EXECUTABLE_FILENAME}"
                StrCpy $8 "true"
              ${endIf}
            !endif
          ${else}
            StrCpy $8 "maybe"
          ${endIf}
          !if "${UN}" == ""
            StrCpy $evbFound $8
          !endif
          ${if} $8 == "true"
            StrCpy $evbProxy $6
            StrCpy $8 "false"
            StrCpy $6 ""
            System::Alloc 65536
            Pop $3
            ; 60: the command line, since Windows 8.1.
            System::Call 'ntdll::NtQueryInformationProcess(p r5, i 60, p r3, i 65536, p 0) i .r4'
            ${if} $4 = 0
              System::Call '*$3(&i2, &i2, w .r6)'
            ${endIf}
            System::Free $3
            ${if} $6 != ""
              System::Call 'shell32::CommandLineToArgvW(w r6, *i .r4) p .r3'
              ${if} $3 != 0
                ${if} $4 = 2
                  System::Call '*$3(p, w .r6)'
                  ${if} $6 S== "--mcp-proxy"
                    StrCpy $8 "true"
                  ${else}
                    ; It also turns every "/" around.
                    System::Call 'kernel32::GetFullPathNameW(w r6, i ${NSIS_MAX_STRLEN}, w .r6, p 0)'
                    StrLen $4 "\app.asar\scripts\evb-mcp-proxy.mjs"
                    StrCpy $6 $6 "" -$4
                    ${if} $6 == "\app.asar\scripts\evb-mcp-proxy.mjs"
                      StrCpy $8 "true"
                    ${endIf}
                  ${endIf}
                ${endIf}
                System::Call 'kernel32::LocalFree(p r3)'
              ${endIf}
            ${endIf}
          ${endIf}
          ${if} $8 == "true"
            Push $5
          ${else}
            StrCpy $7 "true"
            !if "${UN}" == ""
              ${if} $evbFound != "false"
                StrCpy $evbHere "true"
              ${endIf}
            !endif
            ${if} $5 != 0
              System::Call 'kernel32::CloseHandle(p r5)'
            ${endIf}
          ${endIf}
        ${endIf}
        System::Call 'kernel32::Process32NextW(p r1, p r2) i .r9'
      ${Loop}
      System::Free $2
      System::Call 'kernel32::CloseHandle(p r1)'

      ${Do}
        Pop $5
        ${if} $5 == ""
          ${ExitDo}
        ${endIf}
        ${if} $7 == "false"
          DetailPrint "Ends an MCP proxy of the app"
          System::Call 'kernel32::TerminateProcess(p r5, i 0)'
          System::Call 'kernel32::WaitForSingleObject(p r5, i 5000)'
        ${endIf}
        System::Call 'kernel32::CloseHandle(p r5)'
      ${Loop}
      ${if} $7 == "true"
        ${ExitDo}
      ${endIf}
      ; The program that wants the proxy can start it again.
      ${if} $0 >= 6
        ${ExitDo}
      ${endIf}
      ${if} $0 >= 3
      ${andIf} $evbHold == ""
        ; To read, shared with nobody. A virus scanner can have it open for a moment.
        System::Call 'kernel32::CreateFile(t "$evbProxy", i 0x80000000, i 0, p 0, i 3, i 0, p 0) p .r5'
        ${if} $5 != -1
          StrCpy $evbHold $5
        ${endIf}
      ${endIf}
      Sleep 200
    ${Loop}

    ${if} $7 == "false"
    ${andIf} $0 >= 3
      StrCpy $7 "proxy"
    ${endIf}
    ${if} $evbHold != ""
      System::Call 'kernel32::CloseHandle(p $evbHold)'
    ${endIf}
    StrCpy $0 $7
    Pop $9
    Pop $8
    Pop $7
    Pop $6
    Pop $5
    Pop $4
    Pop $3
    Pop $2
    Pop $1
    Exch $0
  FunctionEnd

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
      ${if} $R5 == $evbClearFirst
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
            StrCpy $R5 "$R3\${APP_EXECUTABLE_FILENAME}"
            !insertmacro evbFileType $R5
            ${if} $R5 == "file"
              Delete "$R3\${APP_EXECUTABLE_FILENAME}"
              StrCpy $R5 "$R3\${APP_EXECUTABLE_FILENAME}"
              !insertmacro evbFileType $R5
            ${endIf}
            ; Windows does not delete a program that runs. The app needs its other
            ; files, so they go only when the program is surely gone.
            ${if} $R5 == "none"
              Push ""
              Call ${UN}evbClearFolder
              RMDir "$R3"
              StrCpy $R0 "$R3"
              !insertmacro evbFileType $R0
            ${endIf}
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

; What setup says itself, in every language electron-builder gives the setup.
; It is inserted after the languages and $evbOwnName exist.
; The uninstaller up to 0.1.637 deletes the files of the user in its folder. So the
; message names a new run of setup first and Windows Settings only after a warning.
!macro evbMessages
  LangString evbOwnStays ${LANG_ENGLISH} "$evbOwnName is still installed for your account only. Close it and run this setup again. If it stays, move your own files out of its folder, then remove it in Windows Settings under Apps."
  LangString evbOwnStays ${LANG_GERMAN} "$evbOwnName ist weiterhin nur für Ihr Konto installiert. Schließen Sie es und führen Sie dieses Setup erneut aus. Bleibt es bestehen, verschieben Sie Ihre eigenen Dateien aus seinem Ordner und entfernen Sie es dann in den Windows-Einstellungen unter „Apps“."
  LangString evbOwnStays ${LANG_FRENCH} "$evbOwnName est toujours installé pour votre compte uniquement. Fermez-le et relancez ce programme d'installation. S'il reste présent, sortez vos propres fichiers de son dossier, puis supprimez-le dans les Paramètres Windows, sous Applications."
  LangString evbOwnStays ${LANG_SPANISHINTERNATIONAL} "$evbOwnName sigue instalado solo para su cuenta. Ciérrelo y vuelva a ejecutar este instalador. Si sigue ahí, saque sus propios archivos de su carpeta y después quítelo en Configuración de Windows, en Aplicaciones."
  LangString evbOwnStays ${LANG_SIMPCHINESE} "$evbOwnName 仍然只为您的帐户安装着。请关闭它，然后重新运行此安装程序。如果它仍然存在，请先将您自己的文件移出其文件夹，再在 Windows“设置”的“应用”中将其卸载。"
  LangString evbOwnStays ${LANG_TRADCHINESE} "$evbOwnName 仍然只為您的帳戶安裝著。請關閉它，然後重新執行此安裝程式。如果它仍然存在，請先將您自己的檔案移出其資料夾，再到 Windows「設定」的「應用程式」中將其解除安裝。"
  LangString evbOwnStays ${LANG_JAPANESE} "$evbOwnName は、お使いのアカウント専用としてまだインストールされています。終了してから、このセットアップをもう一度実行してください。それでも残る場合は、ご自分のファイルをそのフォルダーから移動した後、Windows の「設定」の「アプリ」から削除してください。"
  LangString evbOwnStays ${LANG_KOREAN} "$evbOwnName이(가) 아직 사용자 계정에만 설치되어 있습니다. 프로그램을 닫고 이 설치 프로그램을 다시 실행하세요. 그래도 남아 있으면 해당 폴더에서 본인의 파일을 옮긴 다음 Windows 설정의 앱에서 제거하세요."
  LangString evbOwnStays ${LANG_ITALIAN} "$evbOwnName è ancora installato solo per il tuo account. Chiudilo ed esegui di nuovo questa installazione. Se rimane, sposta i tuoi file fuori dalla sua cartella, poi rimuovilo nelle Impostazioni di Windows, in App."
  LangString evbOwnStays ${LANG_DUTCH} "$evbOwnName is nog steeds alleen voor uw account geïnstalleerd. Sluit het en voer deze installatie opnieuw uit. Blijft het staan, verplaats dan uw eigen bestanden uit de map en verwijder het daarna in Windows Instellingen onder Apps."
  LangString evbOwnStays ${LANG_DANISH} "$evbOwnName er stadig kun installeret for din konto. Luk det, og kør denne installation igen. Hvis det bliver liggende, skal du flytte dine egne filer ud af dets mappe og derefter fjerne det i Windows Indstillinger under Apps."
  LangString evbOwnStays ${LANG_SWEDISH} "$evbOwnName är fortfarande installerat bara för ditt konto. Stäng det och kör den här installationen igen. Om det finns kvar flyttar du dina egna filer från dess mapp och tar sedan bort det i Windows Inställningar under Appar."
  LangString evbOwnStays ${LANG_NORWEGIAN} "$evbOwnName er fortsatt installert bare for kontoen din. Lukk det og kjør denne installasjonen på nytt. Hvis det blir værende, flytter du dine egne filer ut av mappen og fjerner det deretter i Windows Innstillinger under Apper."
  LangString evbOwnStays ${LANG_FINNISH} "$evbOwnName on edelleen asennettuna vain sinun tilillesi. Sulje se ja suorita tämä asennus uudelleen. Jos se jää jäljelle, siirrä omat tiedostosi pois sen kansiosta ja poista se sitten Windowsin asetusten kohdasta Sovellukset."
  LangString evbOwnStays ${LANG_RUSSIAN} "$evbOwnName по-прежнему установлен только для вашей учётной записи. Закройте его и запустите эту программу установки ещё раз. Если он останется, переместите свои файлы из его папки, а затем удалите его в параметрах Windows в разделе «Приложения»."
  LangString evbOwnStays ${LANG_PORTUGUESE} "$evbOwnName continua instalado apenas para a sua conta. Feche-o e execute este instalador novamente. Se permanecer, mova os seus próprios ficheiros para fora da pasta dele e depois remova-o nas Definições do Windows, em Aplicações."
  LangString evbOwnStays ${LANG_PORTUGUESEBR} "$evbOwnName continua instalado apenas para a sua conta. Feche-o e execute este instalador novamente. Se ele permanecer, mova seus próprios arquivos para fora da pasta dele e depois remova-o nas Configurações do Windows, em Aplicativos."
  LangString evbOwnStays ${LANG_POLISH} "$evbOwnName jest nadal zainstalowany tylko dla Twojego konta. Zamknij go i uruchom ten instalator ponownie. Jeśli pozostanie, przenieś własne pliki z jego folderu, a następnie usuń go w Ustawieniach systemu Windows w sekcji Aplikacje."
  LangString evbOwnStays ${LANG_UKRAINIAN} "$evbOwnName досі встановлено лише для вашого облікового запису. Закрийте його та запустіть цю програму встановлення ще раз. Якщо він залишиться, перемістіть власні файли з його папки, а потім видаліть його в настройках Windows у розділі «Програми»."
  LangString evbOwnStays ${LANG_CZECH} "$evbOwnName je stále nainstalován jen pro váš účet. Zavřete jej a spusťte tuto instalaci znovu. Pokud zůstane, přesuňte vlastní soubory z jeho složky a potom jej odeberte v Nastavení systému Windows v části Aplikace."
  LangString evbOwnStays ${LANG_SLOVAK} "$evbOwnName je stále nainštalovaný iba pre váš účet. Zatvorte ho a spustite túto inštaláciu znova. Ak zostane, presuňte vlastné súbory z jeho priečinka a potom ho odstráňte v Nastaveniach systému Windows v časti Aplikácie."
  LangString evbOwnStays ${LANG_HUNGARIAN} "A(z) $evbOwnName továbbra is telepítve van, csak az Ön fiókja számára. Zárja be, és futtassa újra ezt a telepítőt. Ha megmarad, helyezze át a saját fájljait a mappájából, majd távolítsa el a Windows Gépház Alkalmazások részében."
  LangString evbOwnStays ${LANG_ARABIC} "لا يزال $evbOwnName مثبتًا لحسابك فقط. أغلقه ثم شغّل برنامج الإعداد هذا مرة أخرى. إذا بقي، فانقل ملفاتك الخاصة من مجلده، ثم أزله من إعدادات Windows ضمن التطبيقات."
  LangString evbOwnStays ${LANG_TURKISH} "$evbOwnName hâlâ yalnızca sizin hesabınız için yüklü. Programı kapatın ve bu kurulumu yeniden çalıştırın. Yine de kalırsa kendi dosyalarınızı klasöründen taşıyın, ardından Windows Ayarları'nda Uygulamalar bölümünden kaldırın."
  LangString evbOwnStays ${LANG_THAI} "$evbOwnName ยังคงติดตั้งไว้สำหรับบัญชีของคุณเท่านั้น ปิดโปรแกรมแล้วเรียกใช้ตัวติดตั้งนี้อีกครั้ง หากยังคงอยู่ ให้ย้ายไฟล์ของคุณออกจากโฟลเดอร์ของโปรแกรม แล้วลบออกในการตั้งค่า Windows ภายใต้ แอป"
  LangString evbOwnStays ${LANG_VIETNAMESE} "$evbOwnName vẫn được cài đặt chỉ cho tài khoản của bạn. Hãy đóng ứng dụng và chạy lại trình cài đặt này. Nếu ứng dụng vẫn còn, hãy chuyển các tệp của bạn ra khỏi thư mục của ứng dụng, rồi gỡ bỏ ứng dụng trong Cài đặt Windows, mục Ứng dụng."
!macroend

; The last page of electron-builder with one more function. It takes its StartApp
; along.
!macro customFinishPage
  Function StartApp
    ${if} ${isUpdated}
      StrCpy $1 "--updated"
    ${else}
      StrCpy $1 ""
    ${endif}
    ${StdUtils.ExecShellAsUser} $0 "$launchLink" "open" "$1"
  FunctionEnd

  !define MUI_FINISHPAGE_RUN
  !define MUI_FINISHPAGE_RUN_FUNCTION "StartApp"
  !define MUI_PAGE_CUSTOMFUNCTION_SHOW evbShowOwnVersion
  !insertmacro MUI_PAGE_FINISH
!macroend

; Belongs below every question to close the app: setup ends a proxy itself, but not
; one it has no right to, for example of another signed-in user.
!macro evbElsewhereTexts
  LangString evbElsewhere ${LANG_ENGLISH} "If no window of ${PRODUCT_NAME} is open, another program, for example an AI assistant, is using it. Close that program."
  LangString evbElsewhere ${LANG_GERMAN} "Wenn kein Fenster von ${PRODUCT_NAME} geöffnet ist, verwendet es ein anderes Programm, zum Beispiel ein KI-Assistent. Schließen Sie dieses Programm."
  LangString evbElsewhere ${LANG_FRENCH} "Si aucune fenêtre de ${PRODUCT_NAME} n'est ouverte, un autre programme, par exemple un assistant IA, l'utilise. Fermez ce programme."
  LangString evbElsewhere ${LANG_SPANISHINTERNATIONAL} "Si no hay ninguna ventana de ${PRODUCT_NAME} abierta, otro programa, por ejemplo un asistente de IA, lo está usando. Cierre ese programa."
  LangString evbElsewhere ${LANG_SIMPCHINESE} "如果没有打开的 ${PRODUCT_NAME} 窗口，则说明另一个程序（例如 AI 助手）正在使用它。请关闭该程序。"
  LangString evbElsewhere ${LANG_TRADCHINESE} "如果沒有開啟的 ${PRODUCT_NAME} 視窗，表示另一個程式（例如 AI 助理）正在使用它。請關閉該程式。"
  LangString evbElsewhere ${LANG_JAPANESE} "${PRODUCT_NAME} のウィンドウが開いていない場合は、別のプログラム (AI アシスタントなど) が使用しています。そのプログラムを終了してください。"
  LangString evbElsewhere ${LANG_KOREAN} "열려 있는 ${PRODUCT_NAME} 창이 없으면 다른 프로그램(예: AI 도우미)이 사용 중입니다. 해당 프로그램을 닫으세요."
  LangString evbElsewhere ${LANG_ITALIAN} "Se non è aperta alcuna finestra di ${PRODUCT_NAME}, lo sta usando un altro programma, ad esempio un assistente IA. Chiudi quel programma."
  LangString evbElsewhere ${LANG_DUTCH} "Als er geen venster van ${PRODUCT_NAME} open is, wordt het gebruikt door een ander programma, bijvoorbeeld een AI-assistent. Sluit dat programma."
  LangString evbElsewhere ${LANG_DANISH} "Hvis intet vindue i ${PRODUCT_NAME} er åbent, bruges det af et andet program, for eksempel en AI-assistent. Luk det program."
  LangString evbElsewhere ${LANG_SWEDISH} "Om inget fönster i ${PRODUCT_NAME} är öppet används det av ett annat program, till exempel en AI-assistent. Stäng det programmet."
  LangString evbElsewhere ${LANG_NORWEGIAN} "Hvis ingen vinduer i ${PRODUCT_NAME} er åpne, brukes det av et annet program, for eksempel en KI-assistent. Lukk det programmet."
  LangString evbElsewhere ${LANG_FINNISH} "Jos mikään sovelluksen ${PRODUCT_NAME} ikkuna ei ole auki, sitä käyttää toinen ohjelma, esimerkiksi tekoälyavustaja. Sulje kyseinen ohjelma."
  LangString evbElsewhere ${LANG_RUSSIAN} "Если ни одно окно ${PRODUCT_NAME} не открыто, программу использует другое приложение, например ИИ-ассистент. Закройте это приложение."
  LangString evbElsewhere ${LANG_PORTUGUESE} "Se não houver nenhuma janela do ${PRODUCT_NAME} aberta, outro programa, por exemplo um assistente de IA, está a utilizá-lo. Feche esse programa."
  LangString evbElsewhere ${LANG_PORTUGUESEBR} "Se nenhuma janela do ${PRODUCT_NAME} estiver aberta, outro programa, por exemplo um assistente de IA, está usando o aplicativo. Feche esse programa."
  LangString evbElsewhere ${LANG_POLISH} "Jeśli żadne okno programu ${PRODUCT_NAME} nie jest otwarte, używa go inny program, na przykład asystent AI. Zamknij ten program."
  LangString evbElsewhere ${LANG_UKRAINIAN} "Якщо жодне вікно ${PRODUCT_NAME} не відкрите, програму використовує інший застосунок, наприклад ШІ-асистент. Закрийте цей застосунок."
  LangString evbElsewhere ${LANG_CZECH} "Pokud není otevřené žádné okno aplikace ${PRODUCT_NAME}, používá ji jiný program, například asistent AI. Zavřete tento program."
  LangString evbElsewhere ${LANG_SLOVAK} "Ak nie je otvorené žiadne okno aplikácie ${PRODUCT_NAME}, používa ju iný program, napríklad asistent AI. Zatvorte tento program."
  LangString evbElsewhere ${LANG_HUNGARIAN} "Ha a(z) ${PRODUCT_NAME} egyetlen ablaka sincs nyitva, egy másik program, például egy MI-asszisztens használja. Zárja be azt a programot."
  LangString evbElsewhere ${LANG_ARABIC} "إذا لم تكن أي نافذة من ${PRODUCT_NAME} مفتوحة، فإن برنامجًا آخر، مثل مساعد ذكاء اصطناعي، يستخدمه. أغلق ذلك البرنامج."
  LangString evbElsewhere ${LANG_TURKISH} "Açık bir ${PRODUCT_NAME} penceresi yoksa, onu başka bir program, örneğin bir yapay zekâ asistanı kullanıyordur. O programı kapatın."
  LangString evbElsewhere ${LANG_THAI} "หากไม่มีหน้าต่างของ ${PRODUCT_NAME} เปิดอยู่ แสดงว่ามีโปรแกรมอื่น เช่น ผู้ช่วย AI กำลังใช้งานอยู่ ให้ปิดโปรแกรมนั้น"
  LangString evbElsewhere ${LANG_VIETNAMESE} "Nếu không có cửa sổ nào của ${PRODUCT_NAME} đang mở thì một chương trình khác, ví dụ trợ lý AI, đang sử dụng ứng dụng này. Hãy đóng chương trình đó."
!macroend

!macro evbNotUpdatedTexts
  LangString evbNotUpdated ${LANG_ENGLISH} "${PRODUCT_NAME} is still open, so the update was not installed. Close it and start the update again."
  LangString evbNotUpdated ${LANG_GERMAN} "${PRODUCT_NAME} ist noch geöffnet, deshalb wurde das Update nicht installiert. Schließen Sie es und starten Sie das Update erneut."
  LangString evbNotUpdated ${LANG_FRENCH} "${PRODUCT_NAME} est encore ouvert, la mise à jour n'a donc pas été installée. Fermez-le et relancez la mise à jour."
  LangString evbNotUpdated ${LANG_SPANISHINTERNATIONAL} "${PRODUCT_NAME} sigue abierto, por lo que la actualización no se ha instalado. Ciérrelo y vuelva a iniciar la actualización."
  LangString evbNotUpdated ${LANG_SIMPCHINESE} "${PRODUCT_NAME} 仍在运行，因此未安装更新。请将其关闭，然后重新开始更新。"
  LangString evbNotUpdated ${LANG_TRADCHINESE} "${PRODUCT_NAME} 仍在執行，因此未安裝更新。請將其關閉，然後重新開始更新。"
  LangString evbNotUpdated ${LANG_JAPANESE} "${PRODUCT_NAME} がまだ開いているため、更新はインストールされませんでした。終了してから、更新をもう一度開始してください。"
  LangString evbNotUpdated ${LANG_KOREAN} "${PRODUCT_NAME}이(가) 아직 열려 있어 업데이트가 설치되지 않았습니다. 닫은 다음 업데이트를 다시 시작하세요."
  LangString evbNotUpdated ${LANG_ITALIAN} "${PRODUCT_NAME} è ancora aperto, quindi l'aggiornamento non è stato installato. Chiudilo e avvia di nuovo l'aggiornamento."
  LangString evbNotUpdated ${LANG_DUTCH} "${PRODUCT_NAME} is nog geopend, daarom is de update niet geïnstalleerd. Sluit het en start de update opnieuw."
  LangString evbNotUpdated ${LANG_DANISH} "${PRODUCT_NAME} er stadig åben, så opdateringen blev ikke installeret. Luk den, og start opdateringen igen."
  LangString evbNotUpdated ${LANG_SWEDISH} "${PRODUCT_NAME} är fortfarande öppet, så uppdateringen installerades inte. Stäng det och starta uppdateringen igen."
  LangString evbNotUpdated ${LANG_NORWEGIAN} "${PRODUCT_NAME} er fortsatt åpen, så oppdateringen ble ikke installert. Lukk den og start oppdateringen på nytt."
  LangString evbNotUpdated ${LANG_FINNISH} "${PRODUCT_NAME} on vielä auki, joten päivitystä ei asennettu. Sulje se ja käynnistä päivitys uudelleen."
  LangString evbNotUpdated ${LANG_RUSSIAN} "Программа ${PRODUCT_NAME} ещё открыта, поэтому обновление не установлено. Закройте её и запустите обновление ещё раз."
  LangString evbNotUpdated ${LANG_PORTUGUESE} "O ${PRODUCT_NAME} ainda está aberto, por isso a atualização não foi instalada. Feche-o e inicie novamente a atualização."
  LangString evbNotUpdated ${LANG_PORTUGUESEBR} "O ${PRODUCT_NAME} ainda está aberto, por isso a atualização não foi instalada. Feche-o e inicie a atualização novamente."
  LangString evbNotUpdated ${LANG_POLISH} "Program ${PRODUCT_NAME} jest nadal otwarty, dlatego aktualizacja nie została zainstalowana. Zamknij go i uruchom aktualizację ponownie."
  LangString evbNotUpdated ${LANG_UKRAINIAN} "Програма ${PRODUCT_NAME} ще відкрита, тому оновлення не встановлено. Закрийте її та запустіть оновлення ще раз."
  LangString evbNotUpdated ${LANG_CZECH} "Aplikace ${PRODUCT_NAME} je stále otevřená, proto aktualizace nebyla nainstalována. Zavřete ji a spusťte aktualizaci znovu."
  LangString evbNotUpdated ${LANG_SLOVAK} "Aplikácia ${PRODUCT_NAME} je stále otvorená, preto aktualizácia nebola nainštalovaná. Zatvorte ju a spustite aktualizáciu znova."
  LangString evbNotUpdated ${LANG_HUNGARIAN} "A(z) ${PRODUCT_NAME} még nyitva van, ezért a frissítés nem lett telepítve. Zárja be, és indítsa el újra a frissítést."
  LangString evbNotUpdated ${LANG_ARABIC} "لا يزال ${PRODUCT_NAME} مفتوحًا، لذلك لم يتم تثبيت التحديث. أغلقه ثم ابدأ التحديث مرة أخرى."
  LangString evbNotUpdated ${LANG_TURKISH} "${PRODUCT_NAME} hâlâ açık olduğundan güncelleme yüklenmedi. Uygulamayı kapatın ve güncellemeyi yeniden başlatın."
  LangString evbNotUpdated ${LANG_THAI} "${PRODUCT_NAME} ยังเปิดอยู่ จึงไม่ได้ติดตั้งการอัปเดต ปิดโปรแกรมแล้วเริ่มการอัปเดตอีกครั้ง"
  LangString evbNotUpdated ${LANG_VIETNAMESE} "${PRODUCT_NAME} vẫn đang mở nên bản cập nhật chưa được cài đặt. Hãy đóng ứng dụng và bắt đầu cập nhật lại."
!macroend

!macro evbSidFunctions UN
  ; Returns the SID of the user this setup runs as, and above it on the stack
  ; "false" if these are the rights of an ordinary user. An administrator without
  ; a question (UAC off, the built-in account, a service) and doubt are "true".
  Function ${UN}evbOwnSid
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
  Function ${UN}evbPersonSid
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
      Call ${UN}evbOwnSid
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
!macroend

!macro customHeader
  !insertmacro evbElsewhereTexts
  !insertmacro evbNotUpdatedTexts
  Var evbFlushed
  Var evbHold
  Var evbProxy
  Var evbClearFrom
  Var evbClearHome
  Var evbClearFirst
  !ifndef BUILD_UNINSTALLER
    Var packageArch
    Var evbRepair
    Var evbLast
    Var evbSuffix
    Var evbProven
    Var evbHidden
    Var evbUnproven
    Var evbAnswered
    Var evbSetup
    Var evbId
    Var evbSince
    Var evbIdState
    Var evbKept
    Var evbGone
    Var evbUnread
    Var evbMask
    Var evbFound
    Var evbHere
    Var evbKnown
    Var evbStage
    Var evbExit
    Var evbAside
    Var evbOldFolder
    Var evbOldElsewhere
    Var evbOwnRegistered
    Var evbUserFolder
    Var evbUser
    Var evbOwnName
    !insertmacro evbMessages

    ; The version of the person at the computer should be gone after a setup for all
    ; users. If it is not, the last page says so. A silent setup has no such page.
    Function evbShowOwnVersion
      ${if} $evbUserFolder != ""
        ReadRegStr $R0 HKU "$evbUser\${INSTALL_REGISTRY_KEY}" InstallLocation
        ${if} $R0 != ""
          ; The name in the list of Windows, with its version.
          ReadRegStr $evbOwnName HKU "$evbUser\${UNINSTALL_REGISTRY_KEY}" DisplayName
          ${if} $evbOwnName == ""
            StrCpy $evbOwnName "${PRODUCT_NAME}"
          ${endIf}
          ; Below the checkbox, which ends at 100u.
          ${NSD_CreateLabel} 120u 110u 195u 80u "$(evbOwnStays)"
          Pop $R0
          SetCtlColors $R0 "${MUI_TEXTCOLOR}" "${MUI_BGCOLOR}"
        ${endIf}
      ${endIf}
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
    !insertmacro evbUnfinishedTexts

    ; Takes a name. Returns "true" if $evbMask lists it as unknown.
    Function evbIsUnknown
      Exch $R0
      Push $R1
      Push $R2
      Push $R3
      StrCpy $R0 "|$R0|"
      StrLen $R1 $R0
      StrCpy $R2 0
      ${Do}
        StrCpy $R3 $evbMask $R1 $R2
        ${if} $R3 == $R0
        ${orIf} $R3 == ""
          ${ExitDo}
        ${endIf}
        IntOp $R2 $R2 + 1
      ${Loop}
      ${if} $R3 == $R0
        StrCpy $R0 "true"
      ${else}
        StrCpy $R0 "false"
      ${endIf}
      Pop $R3
      Pop $R2
      Pop $R1
      Exch $R0
    FunctionEnd

    ; Adds a shipped file in folder $R0 to the count $R1, and its name and size to
    ; the hash $R2.
    Function evbMeasure
      Exch $R3
      Push $R4
      Push $R5
      StrCpy $R4 $R3 1 -1
      StrCpy $R5 "true"
      ${if} $R4 != "\"
        Push "?$R3"
        Call evbIsUnknown
        Pop $R5
      ${endIf}
      ${if} $R5 == "false"
        StrCpy $R4 "$R0\$R3"
        !insertmacro evbFileType $R4
        ${if} $R4 == "none"
          StrCpy $R5 "true"
        ${elseIfNot} ${FileExists} "$R0\$R3"
          ; Nobody can say whether it is there.
          StrCpy $evbUnread "$evbUnread|?$R3|"
          StrCpy $R5 "true"
        ${endIf}
      ${endIf}
      ${if} $R5 == "false"
        IntOp $R1 $R1 + 1
        Push "$R3"
        Call evbIsUnknown
        Pop $R5
        ${if} $R5 == "true"
          StrCpy $R5 "unknown"
        ${else}
          StrCpy $R5 "unknown"
          ClearErrors
          FileOpen $R4 "$R0\$R3" r
          ${ifNot} ${errors}
            FileSeek $R4 0 END $R5
            FileClose $R4
          ${else}
            StrCpy $evbUnread "$evbUnread|$R3|"
          ${endIf}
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
    ; and sizes and the hash of the program, or into "" without a program. What $evbMask
    ; lists is not looked at. $evbUnread then lists what else could not be read.
    Function evbFingerprint
      Exch $R0
      Push $R1
      Push $R2
      Push $R3
      Push $R4
      StrCpy $R3 ""
      StrCpy $evbUnread ""
      StrCpy $R4 "none"
      ${if} $R0 != ""
        StrCpy $R4 "$R0\${APP_EXECUTABLE_FILENAME}"
        !insertmacro evbFileType $R4
      ${endIf}
      ${if} $R4 == "none"
        ; No version.
      ${elseIfNot} ${FileExists} "$R0\${APP_EXECUTABLE_FILENAME}"
        StrCpy $evbUnread "|?${APP_EXECUTABLE_FILENAME}|"
      ${else}
        StrCpy $R1 0
        StrCpy $R2 ""
        !define EVB_MEASURE
        !insertmacro evbShippedNames
        !undef EVB_MEASURE
        Push "*"
        Call evbIsUnknown
        Pop $R4
        ${if} $R4 == "true"
          StrCpy $R3 "unknown"
        ${else}
          ${StdUtils.HashFile} $R3 "SHA2-256" "$R0\${APP_EXECUTABLE_FILENAME}"
          StrLen $R4 $R3
          ${if} $R4 <> 64
            StrCpy $R3 "unknown"
            StrCpy $evbUnread "$evbUnread|*|"
          ${endIf}
        ${endIf}
        StrCpy $R3 "$R1 $R2 $R3"
      ${endIf}
      StrCpy $R0 $R3
      Pop $R4
      Pop $R3
      Pop $R2
      Pop $R1
      Exch $R0
    FunctionEnd

    ; Takes a folder, returns its fingerprint for the record. What cannot be read for
    ; some seconds is listed behind it as unknown.
    Function evbReceipt
      Exch $R0
      Push $R1
      Push $R2
      StrCpy $evbMask ""
      StrCpy $R2 0
      ${Do}
        Push "$R0"
        Call evbFingerprint
        Pop $R1
        IntOp $R2 $R2 + 1
        ${if} $evbUnread == ""
        ${orIf} $R2 >= 5
          ${ExitDo}
        ${endIf}
        Sleep 1000
      ${Loop}
      ${if} $R1 == ""
        StrCpy $R0 ""
      ${else}
        StrCpy $R0 "$R1$evbUnread"
      ${endIf}
      Pop $R2
      Pop $R1
      Exch $R0
    FunctionEnd

    ; Takes a folder and the recorded fingerprint of a version, and compares what is
    ; known. Returns "same", "other", also if
    ; there is no version, or "unreadable". A virus scanner can keep a file from being
    ; read for a moment, so that is tried for some seconds.
    Function evbJudge
      Exch $R1
      Exch
      Exch $R0
      Push $R2
      Push $R3
      Push $R4
      StrCpy $evbMask ""
      StrCpy $R2 $R1 1 -1
      ${if} $R2 == "|"
        StrCpy $evbMask $R1
      ${endIf}
      StrCpy $R3 0
      ${Do}
        ${if} $R1 == ""
          StrCpy $R2 "other"
          ${ExitDo}
        ${endIf}
        Push "$R0"
        Call evbFingerprint
        Pop $R2
        ; Without the list behind it.
        StrLen $R4 $R2
        ${if} $evbMask == ""
          StrCpy $R4 $R1
        ${else}
          StrCpy $R4 $R1 $R4
        ${endIf}
        ${if} $R2 != ""
        ${andIf} $evbUnread == ""
        ${andIf} $R2 == $R4
          StrCpy $R2 "same"
          ${ExitDo}
        ${endIf}
        ${if} $evbUnread == ""
          StrCpy $R2 "other"
          ${ExitDo}
        ${endIf}
        StrCpy $R2 "unreadable"
        IntOp $R3 $R3 + 1
        ${if} $R3 >= 5
          ${ExitDo}
        ${endIf}
        Sleep 1000
      ${Loop}
      StrCpy $R0 $R2
      Pop $R4
      Pop $R3
      Pop $R2
      Exch $R0
      Exch
      Pop $R1
    FunctionEnd

    ; Takes the path of a running program. Returns "true" if it is the app in one of the
    ; three folders, also under another spelling such as a short name, "maybe" if that
    ; cannot be found out, and "false" otherwise.
    Function evbIsOurs
      Exch $R0
      Push $R1
      Push $R2
      Push $R3
      Push $R4
      StrCpy $R1 "false"
      Push "$R0"
      Call evbRealPath
      Pop $R2
      ${if} $R2 == ""
        StrCpy $R1 "maybe"
      ${endIf}
      StrCpy $R4 0
      ${Do}
        IntOp $R4 $R4 + 1
        ${if} $R4 = 1
          StrCpy $R3 $INSTDIR
        ${elseif} $R4 = 2
          StrCpy $R3 $evbOldFolder
        ${elseif} $R4 = 3
          StrCpy $R3 $evbUserFolder
        ${else}
          ${ExitDo}
        ${endIf}
        ${if} $R3 != ""
          StrCpy $R3 "$R3\${APP_EXECUTABLE_FILENAME}"
          ${if} $R3 == $R0
            StrCpy $R1 "true"
            ${ExitDo}
          ${endIf}
          Push "$R3"
          Call evbRealPath
          Pop $R3
          ${if} $R3 != ""
          ${andIf} $R3 == $R2
            StrCpy $R1 "true"
            ${ExitDo}
          ${endIf}
        ${endIf}
      ${Loop}
      StrCpy $R0 $R1
      Pop $R4
      Pop $R3
      Pop $R2
      Pop $R1
      Exch $R0
    FunctionEnd

    ; Takes two folders. Ends MCP proxies that run from them, and returns "true" if the
    ; app runs from one of them, or if that cannot be found out. One that surely runs from
    ; another folder does not count.
    Function evbRunsIn
      Exch $R1
      Exch
      Exch $R0
      Push $INSTDIR
      Push $evbOldFolder
      Push $evbUserFolder
      StrCpy $INSTDIR $R0
      StrCpy $evbOldFolder $R1
      StrCpy $evbUserFolder ""
      Call evbIsRunning
      Pop $R0
      StrCpy $R0 $evbHere
      Pop $evbUserFolder
      Pop $evbOldFolder
      Pop $INSTDIR
      Exch $R0
      Exch
      Pop $R1
    FunctionEnd

    ; Takes the folder of a version that is not complete, and the one set aside for
    ; it. Returns "true" if the complete old version is back in its place. The other
    ; one takes the name it was unpacked under, or a free one, to be cleared. A file of the user in
    ; it returns to the app.
    Function evbPutBack
      Exch $R1
      Exch
      Exch $R0
      Push $R2
      Push $R3
      Push $R4
      Push $R5
      StrCpy $R5 "false"
      StrCpy $R2 $R1 "" -8
      StrCpy $R2 "$R0.new-$R2"
      ${DoWhile} ${FileExists} "$R2"
        Sleep 50
        System::Call 'kernel32::GetTickCount() i .R4'
        IntFmt $R4 "%08X" $R4
        StrCpy $R2 "$R0.new-$R4"
      ${Loop}
      ReadRegStr $R4 SHELL_CONTEXT "${EVB_REPAIR_KEY}" OldApp
      Push "$R1"
      Push "$R4"
      Call evbJudge
      Pop $R3
      ${if} $R3 == "same"
        StrCpy $evbFlushed "true"
        !insertmacro evbRecord "${EVB_FOLDERS_KEY}" "$R2" "$R0"
        ; Before the move: a cut after it must not leave the name of the new version.
        !insertmacro evbReturnEntries
        !insertmacro evbFlushRegistry
        ${if} $evbFlushed == "true"
          StrCpy $R4 0
          ${Do}
            ; Windows moves the folder of a program that runs, if it holds no file open
            ; there, as the native app. So nothing moves while the app is open.
            Push "$R0"
            Push "$R1"
            Call evbRunsIn
            Pop $R3
            ${if} $R3 != "true"
              ${if} ${FileExists} "$R0"
                Rename "$R0" "$R2"
              ${endIf}
              ${ifNot} ${FileExists} "$R0"
                Rename "$R1" "$R0"
              ${endIf}
            ${endIf}
            ${ifNot} ${FileExists} "$R1"
              StrCpy $R5 "true"
              ${ExitDo}
            ${endIf}
            IntOp $R4 $R4 + 1
            ${if} $R4 >= 15
              ; Half an app is better than none, until the next setup. It stays where it
              ; is if somebody has opened it there. The record names both folders.
              ${ifNot} ${FileExists} "$R0"
                Push "$R2"
                Push "$R2"
                Call evbRunsIn
                Pop $R3
                ${if} $R3 == "true"
                  StrCpy $evbExit ${EVB_IN_USE}
                ${else}
                  Rename "$R2" "$R0"
                ${endIf}
              ${endIf}
              ${ExitDo}
            ${endIf}
            Sleep 1000
          ${Loop}
        ${endIf}
      ${endIf}
      StrCpy $R0 $R5
      Pop $R5
      Pop $R4
      Pop $R3
      Pop $R2
      Exch $R0
      Exch
      Pop $R1
    FunctionEnd

    ; Takes the path of a shortcut of ours. While the app has no folder, Windows
    ; leads the shortcut to the one set aside. Only then it is led back.
    Function evbMendShortcut
      Exch $R0
      Push $R1
      Push $R2
      Push $R3
      Push $R4
      ${if} ${FileExists} "$R0"
        !insertmacro ComHlpr_CreateInProcInstance ${CLSID_ShellLink} ${IID_IShellLink} R1 ""
        ${if} $R1 P<> 0
          ${IUnknown::QueryInterface} $R1 '("${IID_IPersistFile}",.R2)'
          ${if} $R2 P<> 0
            StrCpy $R3 ""
            ${IPersistFile::Load} $R2 '(R0,2)'
            ${IShellLink::GetPath} $R1 '(.R3,${NSIS_MAX_STRLEN},0,0)'
            StrLen $R4 "$INSTDIR.old-"
            StrCpy $R3 $R3 $R4
            ${if} $R3 == "$INSTDIR.old-"
              ${IShellLink::SetPath} $R1 '("$INSTDIR\${APP_EXECUTABLE_FILENAME}")'
              ${IPersistFile::Save} $R2 '(R0,1)'
            ${endIf}
            ${IUnknown::Release} $R2 ""
          ${endIf}
          ${IUnknown::Release} $R1 ""
        ${endIf}
      ${endIf}
      Pop $R4
      Pop $R3
      Pop $R2
      Pop $R1
      Pop $R0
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
          ; Nothing moves while the app is open there.
          Push "$R0"
          Push "$R0"
          Call evbRunsIn
          Pop $R5
          ${if} $R5 != "true"
          ${andIfNot} ${FileExists} "$R1"
            Rename "$R0" "$R1"
          ${endIf}
          StrCpy $R5 "stays"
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
      Push "$R2"
      Call evbJudge
      Pop $R4
      ${if} $R4 == "same"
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

    !insertmacro evbSidFunctions ""

    ; Takes two folders. Returns "true" if they are the same one, also in another spelling.
    Function evbSameFolder
      Exch $R1
      Exch
      Exch $R0
      ${if} $R0 != ""
      ${andIf} $R0 == $R1
        StrCpy $R0 "true"
      ${else}
        Push $R0
        Call evbRealPath
        Pop $R0
        Push $R1
        Call evbRealPath
        Pop $R1
        ${if} $R0 != ""
        ${andIf} $R0 == $R1
          StrCpy $R0 "true"
        ${else}
          StrCpy $R0 "false"
        ${endIf}
      ${endIf}
      Exch
      Pop $R1
      Exch $R0
    FunctionEnd

    ; Takes the Folder of a record that is there and the folder a proof names. Like
    ; evbSameFolder, but "unclear" if nobody can say.
    Function evbAboutFolder
      Exch $R1
      Exch
      Exch $R0
      Push $R2
      StrCpy $R2 ""
      Push $R0
      Push $R1
      Call evbSameFolder
      Pop $R2
      ${if} $R2 == "false"
        Push $R0
        Call evbRealPath
        Pop $R0
        Push $R1
        Call evbRealPath
        Pop $R2
        ${if} $R2 == ""
          !insertmacro evbFileType $R1
          ${if} $R1 == "none"
            StrCpy $R2 "false"
          ${else}
            StrCpy $R2 "unclear"
          ${endIf}
        ${elseif} $R0 == ""
          StrCpy $R2 "unclear"
        ${else}
          StrCpy $R2 "false"
        ${endIf}
      ${endIf}
      StrCpy $R0 $R2
      Pop $R2
      Exch
      Pop $R1
      Exch $R0
    FunctionEnd

    !insertmacro evbIdentify evbIdentifyOwn evbReadOwn
    ; $R5 as for evbReadOther.
    !insertmacro evbIdentify evbIdentifyOther evbReadOther

    ; Sets $evbAnswered to "true" if a setup of the other scope has settled this very
    ; record: it has proven the folder since. What the record says of the app there is
    ; then out of date: no older version may take the place of that one. "unclear" is any
    ; other proof for this folder, and an answer that nobody can tie to this record or to
    ; another one. No time says that a proof is older. Then nothing is cleared, and
    ; nothing takes the place of the version there before a new one is proven.
    Function evbAskOtherScope
      Push $R5
      StrCpy $evbAnswered "false"
      StrCpy $R5 ""
      ${if} $installMode == "all"
        Call evbPersonSid
        Pop $R5
      ${endIf}
      ReadRegStr $R0 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Folder
      ${if} $R0 != ""
      ${andIf} ${FileExists} "$R0\${APP_EXECUTABLE_FILENAME}"
        !insertmacro evbReadOther Id
        StrCpy $R3 $R1
        !insertmacro evbReadOther WholeAt
        StrCpy $R4 $R1
        ${if} $R2 == "unreadable"
          StrCpy $evbAnswered "unclear"
        ${endIf}
        !insertmacro evbReadOther Whole
        ${if} $R1 != ""
          ${if} $R1 S!= $R3
            Push $R0
            Push $R1
            Call evbAboutFolder
            Pop $R1
            ${if} $R1 != "false"
              StrCpy $evbAnswered "unclear"
            ${endIf}
          ${endIf}
        ${elseif} $R2 == "unreadable"
        ${orIf} $R4 != ""
          StrCpy $evbAnswered "unclear"
        ${endIf}

        Call evbIdentifyOwn
        !insertmacro evbReadOther Answer
        StrCpy $R4 $R1 1
        ${if} $R2 == "unreadable"
        ${orIf} $R4 == "*"
        ${orIf} $R1 S== "?$evbSince"
          StrCpy $evbAnswered "unclear"
        ${elseif} $R1 != ""
        ${andIf} $R1 S== $evbId
          ${if} $evbIdState == "bound"
            StrCpy $evbAnswered "true"
          ${else}
            StrCpy $evbAnswered "unclear"
          ${endIf}
        ${endIf}
      ${endIf}
      Pop $R5
    FunctionEnd

    ; Before the own proof goes: if it can be about the record of the other scope, the
    ; answer says so from now on. A setup of 0.2.0 leaves such a proof. Sets $evbKept to
    ; "false" if that is not on the disk. Then the proof has to stay.
    Function evbKeepEvidence
      Push $R0
      Push $R1
      Push $R2
      Push $R3
      Push $R4
      Push $R5
      Push $R6
      StrCpy $evbKept "true"
      StrCpy $R5 ""
      ${if} $installMode == "all"
        Call evbPersonSid
        Pop $R5
      ${endIf}
      !insertmacro evbAnyRecord $R6
      ReadRegStr $R0 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Whole
      ReadRegStr $R3 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Id
      ${if} $R0 != ""
      ${andIf} $R0 S!= $R3
        ReadRegStr $R4 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Answer
        !insertmacro evbReadOther Folder
        ${if} $R2 == "unreadable"
          StrCpy $R0 $R6
        ${elseif} $R1 == ""
          StrCpy $R0 ""
        ${else}
          Push $R1
          Push $R0
          Call evbAboutFolder
          Pop $R1
          Call evbIdentifyOther
          ${if} $R1 == "false"
            ; It is about another folder.
            StrCpy $R0 ""
          ${elseif} $evbIdState == "unreadable"
            StrCpy $R0 $R6
          ${elseif} $evbId != ""
          ${andIf} $R4 S== $evbId
            StrCpy $R0 $R4
          ${else}
            StrCpy $R0 "?$evbSince"
          ${endIf}
        ${endIf}
        ${if} $R0 != ""
          StrCpy $R1 $R4 1
          ${if} $R1 == "*"
            StrCpy $R0 $R4
          ${endIf}
          Push $evbFlushed
          StrCpy $evbFlushed "true"
          !insertmacro evbPutAnswer
          !insertmacro evbFlushRegistry
          StrCpy $evbKept $evbFlushed
          Pop $evbFlushed
        ${endIf}
      ${endIf}
      Pop $R6
      Pop $R5
      Pop $R4
      Pop $R3
      Pop $R2
      Pop $R1
      Pop $R0
    FunctionEnd

    ; The version in $INSTDIR is proven. If the other scope has a record for this folder,
    ; that one is settled. An answer to a record that is not there any more goes. One for
    ; any record stays until none that it can mean is left, or this proof settles it.
    Function evbSayAnswer
      Push $R0
      Push $R1
      Push $R2
      Push $R3
      Push $R4
      Push $R5
      Push $R6
      StrCpy $R5 ""
      ${if} $installMode == "all"
        Call evbPersonSid
        Pop $R5
      ${endIf}
      !insertmacro evbAnyRecord $R6
      Call evbIdentifyOther
      ReadRegStr $R4 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Answer
      !insertmacro evbReadOther Folder
      StrCpy $R0 "false"
      ${if} $R1 != ""
        Push $R1
        Push $INSTDIR
        Call evbAboutFolder
        Pop $R0
      ${endIf}
      StrCpy $R3 $R4 1
      ${if} $R3 == "*"
      ${andIf} $R4 S!= $R6
        ; It is about the record of another person.
        StrCpy $R0 $R4
      ${elseif} $R2 == "unreadable"
      ${orIf} $evbIdState == "unreadable"
        StrCpy $R0 $R6
      ${elseif} $R0 == "true"
      ${andIf} $evbIdState == "bound"
        StrCpy $R0 $evbId
      ${elseif} $R0 != "false"
        StrCpy $R0 "?$evbSince"
      ${elseif} $R1 != ""
      ${andIf} $R4 S== $evbId
        StrCpy $R0 $R4
      ${elseif} $R1 != ""
      ${andIf} $R4 S== "?$evbSince"
        StrCpy $R0 $R4
      ${elseif} $R1 != ""
      ${andIf} $R4 S== $R6
        StrCpy $R0 $R4
      ${else}
        StrCpy $R0 ""
      ${endIf}
      !insertmacro evbPutAnswer
      Pop $R6
      Pop $R5
      Pop $R4
      Pop $R3
      Pop $R2
      Pop $R1
      Pop $R0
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
      ReadRegStr $evbUserFolder HKCU "${INSTALL_REGISTRY_KEY}" InstallLocation
      !insertmacro evbTrimFolder $evbUserFolder
      Call evbIsRunning
      Pop $R0
      ${if} $R0 == "true"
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
    !insertmacro evbSidFunctions "un."

    ; Another folder of the other scope can still have a record, and this app has gone
    ; only from $INSTDIR. So the answer stays unless that record is certainly gone.
    Function un.evbForgetSaid
      Push $R0
      Push $R1
      Push $R2
      Push $R3
      Push $R4
      Push $R5
      Push $R6
      StrCpy $evbFlushed "true"
      StrCpy $R5 ""
      ${if} $installMode == "all"
        Call un.evbPersonSid
        Pop $R5
      ${endIf}
      !insertmacro evbAnyRecord $R6
      ReadRegStr $R0 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Answer
      StrCpy $R4 $R0 1
      !insertmacro evbReadOther Folder
      ${if} $R1 == ""
      ${andIf} $R2 != "unreadable"
        ${if} $R4 != "*"
        ${orIf} $R0 S== $R6
          !insertmacro evbFlushOther
          ${if} $evbFlushed == "true"
            DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" Answer
          ${endIf}
          StrCpy $evbFlushed "true"
        ${endIf}
      ${elseif} $R4 != "*"
        ; A proof of 0.2.0 for a folder that stays can be about that record.
        ReadRegStr $R1 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Whole
        ReadRegStr $R3 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Id
        ${if} $R1 != ""
        ${andIf} $R1 S!= $R3
        ${andIf} $R1 != $INSTDIR
          StrCpy $R4 $R2
          !insertmacro evbReadOther Id
          ${if} $R0 == ""
          ${orIf} $R0 S!= $R1
            !insertmacro evbReadOther Since
            ${if} $R4 == "unreadable"
            ${orIf} $R2 == "unreadable"
              StrCpy $R0 $R6
            ${else}
              StrCpy $R0 "?$R1"
            ${endIf}
            !insertmacro evbRecord "${EVB_REPAIR_KEY}" Answer "$R0"
            !insertmacro evbFlushRegistry
          ${endIf}
        ${endIf}
      ${endIf}
      ${if} $evbFlushed == "true"
        !insertmacro evbForgetProof SHELL_CONTEXT ""
      ${endIf}
      Pop $R6
      Pop $R5
      Pop $R4
      Pop $R3
      Pop $R2
      Pop $R1
      Pop $R0
    FunctionEnd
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

; Asks to close the app, and tries again from AGAIN. A silent setup stops here. So
; far nothing is deleted, and the record stays for the next one.
!macro evbAskToClose AGAIN
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$(appCannotBeClosed)$\r$\n$\r$\n$(evbElsewhere)" /SD IDCANCEL IDRETRY ${AGAIN}
  !insertmacro evbGiveUp
  SetErrorLevel ${EVB_IN_USE}
  Quit
!macroend

; Belongs before every end of a repair that keeps the record. Windows now deletes
; the entry that has run. If no other is written, the user must know: without /SD
; a silent setup shows this too. Any other silent setup that leaves no proven
; version in place says the same.
!macro evbGiveUp
  !ifndef BUILD_UNINSTALLER
    ${if} $evbLast == "true"
      !insertmacro evbShowUnfinished
    ${elseif} $evbRepair == "false"
    ${andIf} $evbProven == "false"
    ${andIf} ${Silent}
      ; No version is proven in its place, and the user has seen nothing. The app that
      ; started setup waits for its end, so Windows Explorer starts the notice.
      ${StdUtils.ExecShellAsUser} $R0 "$evbSetup" "open" "--evb-unfinished"
    ${endIf}
  !endif
!macroend

!macro evbShowUnfinished
  MessageBox MB_OK|MB_ICONEXCLAMATION|MB_TOPMOST|MB_SETFOREGROUND "$(evbUnfinished)$\r$\n$\r$\n$evbSetup"
!macroend

; In every language electron-builder gives the setup. The path of the setup follows.
!macro evbUnfinishedTexts
  LangString evbUnfinished ${LANG_ENGLISH} "An interrupted update of ${PRODUCT_NAME} could not be completed. Close ${PRODUCT_NAME}, then run its setup again:"
  LangString evbUnfinished ${LANG_GERMAN} "Ein unterbrochenes Update von ${PRODUCT_NAME} konnte nicht abgeschlossen werden. Schließen Sie ${PRODUCT_NAME} und führen Sie das Setup erneut aus:"
  LangString evbUnfinished ${LANG_FRENCH} "Une mise à jour interrompue de ${PRODUCT_NAME} n'a pas pu être terminée. Fermez ${PRODUCT_NAME}, puis relancez son programme d'installation :"
  LangString evbUnfinished ${LANG_SPANISHINTERNATIONAL} "No se pudo completar una actualización interrumpida de ${PRODUCT_NAME}. Cierre ${PRODUCT_NAME} y vuelva a ejecutar su instalador:"
  LangString evbUnfinished ${LANG_SIMPCHINESE} "${PRODUCT_NAME} 被中断的更新未能完成。请关闭 ${PRODUCT_NAME}，然后重新运行其安装程序："
  LangString evbUnfinished ${LANG_TRADCHINESE} "${PRODUCT_NAME} 被中斷的更新未能完成。請關閉 ${PRODUCT_NAME}，然後重新執行其安裝程式："
  LangString evbUnfinished ${LANG_JAPANESE} "中断された ${PRODUCT_NAME} の更新を完了できませんでした。${PRODUCT_NAME} を終了してから、セットアップをもう一度実行してください:"
  LangString evbUnfinished ${LANG_KOREAN} "중단된 ${PRODUCT_NAME} 업데이트를 완료하지 못했습니다. ${PRODUCT_NAME}을(를) 닫은 다음 설치 프로그램을 다시 실행하세요:"
  LangString evbUnfinished ${LANG_ITALIAN} "Non è stato possibile completare un aggiornamento interrotto di ${PRODUCT_NAME}. Chiudi ${PRODUCT_NAME}, poi esegui di nuovo la sua installazione:"
  LangString evbUnfinished ${LANG_DUTCH} "Een onderbroken update van ${PRODUCT_NAME} kon niet worden voltooid. Sluit ${PRODUCT_NAME} en voer de installatie opnieuw uit:"
  LangString evbUnfinished ${LANG_DANISH} "En afbrudt opdatering af ${PRODUCT_NAME} kunne ikke fuldføres. Luk ${PRODUCT_NAME}, og kør installationen igen:"
  LangString evbUnfinished ${LANG_SWEDISH} "En avbruten uppdatering av ${PRODUCT_NAME} kunde inte slutföras. Stäng ${PRODUCT_NAME} och kör installationen igen:"
  LangString evbUnfinished ${LANG_NORWEGIAN} "En avbrutt oppdatering av ${PRODUCT_NAME} kunne ikke fullføres. Lukk ${PRODUCT_NAME} og kjør installasjonen på nytt:"
  LangString evbUnfinished ${LANG_FINNISH} "Sovelluksen ${PRODUCT_NAME} keskeytynyttä päivitystä ei voitu viimeistellä. Sulje ${PRODUCT_NAME} ja suorita asennus uudelleen:"
  LangString evbUnfinished ${LANG_RUSSIAN} "Не удалось завершить прерванное обновление ${PRODUCT_NAME}. Закройте ${PRODUCT_NAME} и запустите программу установки ещё раз:"
  LangString evbUnfinished ${LANG_PORTUGUESE} "Não foi possível concluir uma atualização interrompida do ${PRODUCT_NAME}. Feche o ${PRODUCT_NAME} e execute novamente o respetivo instalador:"
  LangString evbUnfinished ${LANG_PORTUGUESEBR} "Não foi possível concluir uma atualização interrompida do ${PRODUCT_NAME}. Feche o ${PRODUCT_NAME} e execute o instalador novamente:"
  LangString evbUnfinished ${LANG_POLISH} "Nie udało się dokończyć przerwanej aktualizacji programu ${PRODUCT_NAME}. Zamknij ${PRODUCT_NAME} i uruchom ponownie jego instalator:"
  LangString evbUnfinished ${LANG_UKRAINIAN} "Не вдалося завершити перерване оновлення ${PRODUCT_NAME}. Закрийте ${PRODUCT_NAME} і запустіть програму встановлення ще раз:"
  LangString evbUnfinished ${LANG_CZECH} "Přerušenou aktualizaci aplikace ${PRODUCT_NAME} se nepodařilo dokončit. Zavřete ${PRODUCT_NAME} a spusťte znovu instalaci:"
  LangString evbUnfinished ${LANG_SLOVAK} "Prerušenú aktualizáciu aplikácie ${PRODUCT_NAME} sa nepodarilo dokončiť. Zatvorte ${PRODUCT_NAME} a znova spustite inštaláciu:"
  LangString evbUnfinished ${LANG_HUNGARIAN} "A(z) ${PRODUCT_NAME} megszakadt frissítését nem sikerült befejezni. Zárja be a(z) ${PRODUCT_NAME} alkalmazást, majd futtassa újra a telepítőjét:"
  LangString evbUnfinished ${LANG_ARABIC} "تعذّر إكمال تحديث متوقف لبرنامج ${PRODUCT_NAME}. أغلق ${PRODUCT_NAME} ثم شغّل برنامج الإعداد مرة أخرى:"
  LangString evbUnfinished ${LANG_TURKISH} "${PRODUCT_NAME} için yarıda kalan güncelleme tamamlanamadı. ${PRODUCT_NAME} uygulamasını kapatın ve kurulumunu yeniden çalıştırın:"
  LangString evbUnfinished ${LANG_THAI} "ไม่สามารถดำเนินการอัปเดต ${PRODUCT_NAME} ที่ถูกขัดจังหวะให้เสร็จสิ้นได้ ปิด ${PRODUCT_NAME} แล้วเรียกใช้ตัวติดตั้งอีกครั้ง:"
  LangString evbUnfinished ${LANG_VIETNAMESE} "Không thể hoàn tất bản cập nhật bị gián đoạn của ${PRODUCT_NAME}. Hãy đóng ${PRODUCT_NAME}, rồi chạy lại trình cài đặt:"
!macroend

; Runs once the scope is chosen and setup is elevated, because both read the
; installation folder again.
!macro customSectionStart
  !insertmacro evbLeaveFolder

  !insertmacro identify_package
  StrCpy $evbRepair "false"
  StrCpy $evbLast "false"
  Call evbAskOtherScope
  StrCpy $R5 ""
  ${GetParameters} $R2
  ClearErrors
  ${GetOptions} $R2 "--evb-repair" $R3
  ${ifNot} ${errors}
    StrCpy $R5 "${EVB_AGAIN_ENTRY}"
  ${endIf}
  ClearErrors
  ${GetOptions} $R2 "--evb-repeat" $R3
  ${ifNot} ${errors}
    StrCpy $R5 "${EVB_REPAIR_ENTRY}"
  ${endIf}
  ${if} $R5 != ""
  ${andIf} $evbAnswered == "true"
    ; There is nothing to repair. This is decided before anything is written.
    StrCpy $evbLast "true"
    !insertmacro evbDropRepair
    !insertmacro quitSuccess
  ${endIf}
  ${if} $R5 != ""
  ${andIf} $evbAnswered == "unclear"
    ; This setup can be older than the version there. A person has to decide.
    StrCpy $evbLast "true"
    !insertmacro evbGiveUp
    SetErrorLevel 2
    Quit
  ${endIf}
  ${if} $R5 != ""
    StrCpy $evbRepair "true"
    StrCpy $evbFlushed "true"
    ReadRegStr $R4 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Tries
    IntOp $R4 $R4 + 1
    ; A repair that cannot be counted would come back for ever.
    !insertmacro evbRecord "${EVB_REPAIR_KEY}" Tries "$R4"
    ; Nothing starts by itself for all users.
    ${if} $installMode == "all"
    ${orIf} $R4 >= ${EVB_REPAIR_TRIES}
    ${orIf} $evbFlushed == "false"
      StrCpy $evbLast "true"
    ${elseif} $R5 == "${EVB_AGAIN_ENTRY}"
      !insertmacro evbArm "${EVB_AGAIN_ENTRY}" "${EVB_AGAIN_ARGUMENTS}"
    ${else}
      !insertmacro evbArm "${EVB_REPAIR_ENTRY}" "${EVB_REPAIR_ARGUMENTS}"
    ${endIf}
    !insertmacro evbFlushRegistry
    ${if} $evbFlushed == "false"
      StrCpy $evbLast "true"
    ${endIf}
  ${endIf}

  ${if} $installMode == "all"
    !insertmacro evbForgetEntries
  ${endIf}
  ReadRegStr $R0 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Folder
  ReadRegStr $R1 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Aside
  ; Finish or undo what an interrupted setup has left.
  !insertmacro evbProve "$R0"
  ${if} $R0 != ""
  ${andIf} $evbProven == "false"
    !insertmacro evbKeepOrStop
    Call evbIdentifyOwn
    ${if} $evbIdState != "bound"
      StrCpy $evbId ""
    ${endIf}
    !insertmacro evbWithdrawProof
  ${endIf}
  ${if} $R0 != ""
  ${andIf} $evbAnswered == "false"
  ${andIf} $R1 != ""
  ${andIf} $evbProven == "false"
  ${andIf} ${FileExists} "$R1\${APP_EXECUTABLE_FILENAME}"
    ; What lies in its place is a new version that does not pass the check of every
    ; file, or no app at all. Any other one stays until the new one is proven.
    RMDir "$R0"
    ${if} ${FileExists} "$R0"
      StrCpy $R3 "same"
      StrCpy $R4 "none"
      ${if} ${FileExists} "$R0\${APP_EXECUTABLE_FILENAME}"
        ReadRegStr $R4 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Damaged
        Push "$R0"
        Push "$R4"
        Call evbJudge
        Pop $R3
        ${if} $R3 != "same"
          ; Cut before it was judged. Once it is registered, it has passed the first
          ; check and can be in use: then it stays until the next one is proven.
          StrCpy $R4 ""
          ReadRegStr $R2 SHELL_CONTEXT "${EVB_REPAIR_KEY}" DisplayVersion
          ReadRegStr $R5 SHELL_CONTEXT "${UNINSTALL_REGISTRY_KEY}" DisplayVersion
          ${if} $R2 == $R5
            ReadRegStr $R4 SHELL_CONTEXT "${EVB_REPAIR_KEY}" NewApp
          ${endIf}
          Push "$R0"
          Push "$R4"
          Call evbJudge
          Pop $R3
        ${endIf}
      ${endIf}
      ${if} $R3 == "same"
        Push "$R0"
        Push "$R1"
        Call evbPutBack
        Pop $R2
        ${if} $R2 != "true"
          ; For the next setup: this one can go on, and its own version is then NewApp.
          !insertmacro evbRecord "${EVB_REPAIR_KEY}" Damaged "$R4"
        ${endIf}
      ${endIf}
    ${endIf}
    ; It was stopped between the two moves: the old version returns, but not while
    ; somebody has opened it where it is.
    evbReturn:
    StrCpy $R2 0
    ${Do}
      RMDir "$R0"
      ${if} ${FileExists} "$R0\*.*"
        ${ExitDo}
      ${endIf}
      Push "$R1"
      Push "$R1"
      Call evbRunsIn
      Pop $R3
      ${if} $R3 != "true"
        Rename "$R1" "$R0"
      ${endIf}
      IntOp $R2 $R2 + 1
      ${ifNot} ${FileExists} "$R1\*.*"
      ${orIf} $R2 >= 15
        ${ExitDo}
      ${endIf}
      Sleep 1000
    ${Loop}
    ; Windows leads a shortcut to the folder set aside, so the app can run there.
    ${ifNot} ${FileExists} "$R0\*.*"
    ${andIf} ${FileExists} "$R1\*.*"
      !insertmacro evbAskToClose evbReturn
    ${endIf}
    !insertmacro evbProve "$R0"
  ${endIf}
  ; An unproven version in place: its record and every folder stay until the new
  ; one is proven.
  ${if} $R0 == ""
    StrCpy $evbProven "true"
  ${endIf}
  ${if} $evbProven == "true"
    evbClearAgain:
    !insertmacro evbClearFolders
    ; electron-builder looks for a running app only in a setup that Windows has not
    ; raised. Here one can run in a folder that is still recorded.
    StrCpy $R2 0
    ${Do}
      EnumRegValue $R3 SHELL_CONTEXT "${EVB_FOLDERS_KEY}" $R2
      ${if} $R3 == ""
        ${ExitDo}
      ${endIf}
      IntOp $R2 $R2 + 1
      ${if} ${FileExists} "$R3\${APP_EXECUTABLE_FILENAME}"
        StrCpy $evbOldFolder $R3
        Call evbIsRunning
        Pop $R4
        ${if} $R4 == "true"
          !insertmacro evbAskToClose evbClearAgain
        ${endIf}
      ${endIf}
    ${Loop}
  ${endIf}
  StrCpy $evbUnproven "false"
  ${if} $evbProven == "false"
  ${andIf} $evbAnswered != "true"
    StrCpy $evbUnproven "true"
  ${endIf}

  ${if} $evbRepair == "true"
    ; Without the app and without its moved folder, the user has removed it.
    ${ifNot} ${FileExists} "$R0\${APP_EXECUTABLE_FILENAME}"
      ${if} $R0 == ""
      ${orIf} $R1 == ""
      ${orIfNot} ${FileExists} "$R1\*.*"
        !insertmacro evbDropRepair
        !insertmacro quitSuccess
      ${endIf}
    ${endIf}
    StrCpy $INSTDIR "$R0"
  ${endIf}

  ReadRegStr $evbOldFolder SHELL_CONTEXT "${INSTALL_REGISTRY_KEY}" InstallLocation
  ; After a cut the new version can be registered, and the other one still be there.
  ReadRegStr $R0 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Other
  ${if} $R0 != ""
  ${andIf} $R0 != $INSTDIR
  ${andIf} ${FileExists} "$R0\${APP_EXECUTABLE_FILENAME}"
    StrCpy $evbOldFolder $R0
  ${endIf}
  ; Who started this setup, and does this person have a version of their own?
  ; The record of another person stays.
  StrCpy $evbUser ""
  StrCpy $evbUserFolder ""
  ${if} $installMode == "all"
    ReadRegStr $evbUser SHELL_CONTEXT "${EVB_REPAIR_KEY}" User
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

  ; Is the version in this folder the one the entries lead to?
  StrCpy $evbOwnRegistered "false"
  ReadRegStr $R0 SHELL_CONTEXT "${INSTALL_REGISTRY_KEY}" InstallLocation
  !insertmacro evbTrimFolder $R0
  ${if} $R0 == $INSTDIR
    StrCpy $evbOwnRegistered "true"
  ${endIf}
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
; Nor does it start a path that has no plain form: see evbPlainPath.
!macro evbArm ENTRY ARGUMENTS
  StrCpy $R2 '"$evbSetup" ${ARGUMENTS} /currentuser'
  StrLen $R3 $R2
  ${if} $R3 >= 260
    GetFullPathName /SHORT $R2 "$evbSetup"
    StrCpy $R2 '"$R2" ${ARGUMENTS} /currentuser'
    StrLen $R3 $R2
  ${endIf}
  StrCpy $R4 $evbSetup 4
  ${if} $R3 < 260
  ${andIf} $R4 != "\\?\"
    WriteRegStr SHELL_CONTEXT "${EVB_RUN_ONCE}" "${ENTRY}" "$R2"
  ${endIf}
  ReadRegStr $R1 SHELL_CONTEXT "${EVB_RUN_ONCE}" "${ENTRY}"
  ${if} $R1 != $R2
  ${orIf} $R4 == "\\?\"
    StrCpy $evbFlushed "false"
  ${endIf}
!macroend

; The new version has lost a file in its place, or one was changed: the complete old
; one returns. The record tells a later setup that the damaged one is not the work of
; somebody else.
!macro evbTakeBack
  Push "$INSTDIR"
  Call evbReceipt
  Pop $R1
  !insertmacro evbRecord "${EVB_REPAIR_KEY}" Damaged "$R1"
  ${if} ${FileExists} "$evbAside"
    Push "$INSTDIR"
    Push "$evbAside"
    Call evbPutBack
    Pop $R0
  ${endIf}
!macroend

; Takes a damaged version away where no other was. While it is open it stays, with the
; record, for the next setup.
!macro evbTakeAway
  StrCpy $R1 0
  ${Do}
    Push "$INSTDIR"
    Push "$INSTDIR"
    Call evbRunsIn
    Pop $R0
    ${if} $R0 != "true"
      Rename "$INSTDIR" "$evbStage"
      ${ExitDo}
    ${endIf}
    IntOp $R1 $R1 + 1
    ${if} $R1 >= 15
      ${ExitDo}
    ${endIf}
    Sleep 1000
  ${Loop}
!macroend

; Every file has passed the last check. From now on this is the complete version: the
; setup of a later one can prove it too, and does not put an older one back over it.
!macro evbAccept
  StrCpy $evbFlushed "true"
  ReadRegStr $R1 SHELL_CONTEXT "${EVB_REPAIR_KEY}" NewApp
  ; It can have been accepted before.
  ${if} $R1 != ""
    !insertmacro evbRecord "${EVB_REPAIR_KEY}" OldApp "$R1"
    ${if} $evbFlushed == "true"
      DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" Unsure
      DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" NewApp
      !insertmacro evbFlushRegistry
    ${endIf}
  ${endIf}
  ; The app reads this: only the record is left to clear.
  ${if} $evbFlushed == "true"
    !insertmacro evbSayWhole
  ${endIf}
!macroend

; Belongs after a proof. A setup of the other scope that was cut in this folder is
; settled too. With the rights of an administrator the record of the person at the
; computer must not lead to other folders: those stay recorded for a process of theirs.
!macro evbForgetOtherScope
  ${if} $installMode == "all"
    Call evbPersonSid
    Pop $R1
    ReadRegStr $R0 HKU "$R1\${EVB_REPAIR_KEY}" Folder
    Push $R0
    Push $INSTDIR
    Call evbSameFolder
    Pop $R2
    ${if} $R1 != ""
    ${andIf} $R2 == "true"
      !insertmacro evbDropEntries HKU "$R1\"
      !insertmacro evbForgetApp HKU "$R1\"
      !insertmacro evbForgetWhole HKU "$R1\"
      DeleteRegValue HKU "$R1\${EVB_REPAIR_KEY}" Aside
      !insertmacro evbDropEmptyKey HKU "$R1\${EVB_REPAIR_KEY}"
    ${endIf}
  ${else}
    ReadRegStr $R0 HKLM "${EVB_REPAIR_KEY}" Folder
    Push $R0
    Push $INSTDIR
    Call evbSameFolder
    Pop $R2
    ${if} $R2 == "true"
      DeleteRegValue HKCU "${EVB_RUN_ONCE}" "${EVB_ASK_ENTRY}"
      ClearErrors
      WriteRegStr HKLM "${EVB_REPAIR_KEY}" Folder "$R0"
      ${ifNot} ${errors}
        SetShellVarContext all
        StrCpy $installMode "all"
        !insertmacro evbForgetRepair
        !insertmacro evbForgetProof HKLM ""
        ; It was about the record of this user, unless it names somebody else.
        ReadRegStr $R0 HKLM "${EVB_REPAIR_KEY}" Answer
        Call evbPersonSid
        Pop $R1
        StrCpy $R2 $R0 1
        ${if} $R2 != "*"
        ${orIf} $R0 S== "*$R1"
          DeleteRegValue HKLM "${EVB_REPAIR_KEY}" Answer
        ${endIf}
        DeleteRegValue HKLM "${EVB_REPAIR_KEY}" User
        !insertmacro evbDropEmptyKey HKLM "${EVB_REPAIR_KEY}"
        !insertmacro evbFlushRegistry
        StrCpy $installMode "CurrentUser"
        SetShellVarContext current
      ${endIf}
    ${endIf}
  ${endIf}
!macroend

; An ordinary user cannot remove the record for all users. Then the own one says that
; the folder is whole.
; Belongs before the own record goes, or a cut would leave no proof.
!macro evbAnswerOtherScope
  StrCpy $evbFlushed "true"
  !insertmacro evbSayWhole
!macroend

; Writes what electron-builder's section writes for the app, for the one in FOLDER.
!macro evbRegister FOLDER
  Push $INSTDIR
  StrCpy $INSTDIR "${FOLDER}"
  StrCpy $appExe "$INSTDIR\${APP_EXECUTABLE_FILENAME}"
  StrCpy $keepShortcuts "false"
  ; A shortcut starts the app in the folder that is current here.
  SetOutPath "$INSTDIR"
  !insertmacro registryAddInstallInfo
  !insertmacro addStartMenuLink $keepShortcuts
  !insertmacro addDesktopLink $keepShortcuts
  !insertmacro evbLeaveFolder
  !ifmacrodef registerFileAssociations
    !insertmacro registerFileAssociations
  !endif
  !insertmacro customInstall
  Pop $INSTDIR
!macroend

!macro evbEndSetup
  ; The record goes if the old version is proven in place, or if there was none.
  !insertmacro evbProve "$INSTDIR"
  ${if} $evbUnproven == "false"
  ${andIfNot} ${FileExists} "$INSTDIR"
  ${andIfNot} ${FileExists} "$evbAside"
    StrCpy $evbProven "true"
  ${endIf}
  ${if} $evbProven == "true"
    ${if} ${FileExists} "$INSTDIR\${APP_EXECUTABLE_FILENAME}"
      ; Until this record is gone, only a proof with its own Since settles it.
      !insertmacro evbSayProof
      !insertmacro evbFlushRegistry
    ${endIf}
    !insertmacro evbForgetRepair
    !insertmacro evbForgetProof SHELL_CONTEXT ""
    !insertmacro evbDropEmptyKey SHELL_CONTEXT "${EVB_REPAIR_KEY}"
    !insertmacro evbFlushRegistry
  ${else}
    !insertmacro evbGiveUp
  ${endIf}
  SetErrorLevel $evbExit
  Quit
!macroend

; Runs instead of electron-builder's removal of the old version, which came
; before the new one was in place.
!macro customReplace
  StrCpy $evbExit 2
  !insertmacro evbKeepOrStop
  evbChooseNames:
  System::Call 'kernel32::GetTickCount() i .R0'
  IntFmt $evbSuffix "%08X" $R0
  StrCpy $evbStage "$INSTDIR.new-$evbSuffix"
  StrCpy $evbGone "$INSTDIR.old-$evbSuffix"
  ${if} ${FileExists} "$evbStage"
  ${orIf} ${FileExists} "$evbGone"
    Sleep 50
    Goto evbChooseNames
  ${endIf}
  StrCpy $evbAside "$evbGone"

  StrCpy $evbFlushed "true"
  ; What an earlier setup left unproven proves nothing now. If the complete version
  ; from before it is still set aside, that one stays the way back, and the record
  ; keeps naming it, also if a file of it cannot be read now: nobody can say then that
  ; it is another one. It is proven before it returns. The update goes on, or a broken
  ; file would stop it for ever.
  StrCpy $R1 ""
  StrCpy $evbKnown "false"
  ${if} $evbUnproven == "false"
    Push "$INSTDIR"
    Call evbReceipt
    Pop $R1
  ${elseif} $evbAnswered == "unclear"
    ; The version there can be a proven one that is newer than what is set aside, so it is
    ; the way back. Nobody has proven it for certain, so every folder stays recorded.
    Push "$INSTDIR"
    Call evbReceipt
    Pop $R1
    ; Before OldApp: that must never name this version without the mark.
    !insertmacro evbRecord "${EVB_REPAIR_KEY}" Unsure "1"
  ${else}
    ReadRegStr $R0 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Folder
    ReadRegStr $R2 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Aside
    ReadRegStr $R3 SHELL_CONTEXT "${EVB_REPAIR_KEY}" OldApp
    ${if} $R0 == $INSTDIR
    ${andIf} $R2 != ""
    ${andIf} $R3 != ""
      Push "$R2"
      Push "$R3"
      Call evbJudge
      Pop $R0
      ${if} $R0 != "other"
        StrCpy $evbAside "$R2"
        StrCpy $evbKnown "true"
      ${else}
        ; It can be back in its place already.
        Push "$INSTDIR"
        Push "$R3"
        Call evbJudge
        Pop $R0
        ${if} $R0 != "other"
          StrCpy $evbKnown "true"
        ${endIf}
      ${endIf}
      ${if} $evbKnown == "true"
        StrCpy $R1 "$R3"
      ${endIf}
    ${endIf}
  ${endIf}
  !insertmacro evbRecord "${EVB_REPAIR_KEY}" Folder "$INSTDIR"
  !insertmacro evbRecord "${EVB_REPAIR_KEY}" Aside "$evbAside"
  !insertmacro evbRecord "${EVB_FOLDERS_KEY}" "$evbGone" "$INSTDIR"
  !insertmacro evbRecord "${EVB_REPAIR_KEY}" OldApp "$R1"
  ; A way back that stays the same stays as unsure as it was.
  ${if} $evbKnown == "false"
  ${andIf} $evbAnswered != "unclear"
    DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" Unsure
  ${endIf}
  ${if} $evbKnown == "false"
    ; What the list of Windows says of it. Its other entries and its shortcuts name only
    ; the folder and the program, which stay the same.
    !insertmacro evbKeepEntry DisplayName
    !insertmacro evbKeepEntry DisplayVersion
    !insertmacro evbKeepEntry DisplayIcon
    !insertmacro evbKeepEntry EstimatedSize
  ${endIf}
  ${if} $evbOldFolder != $INSTDIR
    !insertmacro evbRecord "${EVB_REPAIR_KEY}" Other "$evbOldFolder"
  ${else}
    DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" Other
  ${endIf}
  DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" NewApp
  ; What a person has to start if no repair is left.
  !insertmacro evbRecord "${EVB_REPAIR_KEY}" Installer "$evbSetup"
  ; Last, because from here on it is another record. A repair goes on with its own.
  Call evbIdentifyOwn
  ${if} $evbRepair == "false"
  ${orIf} $evbIdState != "bound"
    System::Call 'kernel32::GetSystemTimeAsFileTime(*l .R0)'
    StrCpy $R1 ""
    System::Call 'ole32::CoCreateGuid(g .R1) i .R2'
    ${if} $R2 != 0
    ${orIf} $R1 == ""
      StrCpy $evbFlushed "false"
    ${endIf}
    StrCpy $evbId "$R0-$R1"
    !insertmacro evbRecord "${EVB_REPAIR_KEY}" Since "$R0"
    !insertmacro evbRecord "${EVB_REPAIR_KEY}" Id "$evbId"
  ${endIf}
  !insertmacro evbWithdrawProof
  !insertmacro evbRecord "${EVB_FOLDERS_KEY}" "$evbStage" ""
  ${if} $evbUser != ""
    !insertmacro evbRecord "${EVB_REPAIR_KEY}" User "$evbUser"
  ${elseif} $installMode == "all"
    DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" User
  ${endIf}
  !insertmacro evbFlushRegistry
  ${if} $evbFlushed == "false"
    Goto evbNotArmed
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
  Call evbReceipt
  Pop $R1
  ${if} $R1 == ""
    Goto evbUnpackFailed
  ${endIf}
  !insertmacro evbRecord "${EVB_REPAIR_KEY}" NewApp "$R1"

  ; Without a repair on the disk, an installed version is not touched. In a repair,
  ; Windows keeps the entry it runs until setup has ended.
  ${if} $installMode != "all"
  ${andIf} $evbRepair == "false"
    DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" Tries
    !insertmacro evbArm "${EVB_REPAIR_ENTRY}" "${EVB_REPAIR_ARGUMENTS}"
  ${endIf}
  !insertmacro evbFlushRegistry
  ${if} $installMode != "all"
  ${andIf} $evbRepair == "false"
  ${andIf} $evbFlushed == "true"
    ; The repair of an earlier setup can be an older version, and would run beside this
    ; one. Until now it was the only one.
    DeleteRegValue SHELL_CONTEXT "${EVB_RUN_ONCE}" "${EVB_AGAIN_ENTRY}"
    !insertmacro evbFlushRegistry
  ${endIf}
  ${if} $evbFlushed == "false"
  ${andIf} ${FileExists} "$INSTDIR\*.*"
    Goto evbNotArmed
  ${endIf}

  StrCpy $R1 0
  evbMove:
  ; Unpacking takes a while. The app can be open again, and is asked about like a held
  ; file. An MCP proxy that has started again is ended.
  Call evbIsRunning
  Pop $R0
  ${if} $R0 == "true"
    Goto evbHeld
  ${endIf}
  ClearErrors
  ${if} ${FileExists} "$INSTDIR\*.*"
    Rename "$INSTDIR" "$evbGone"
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
    ; A shortcut can have opened the old version where it is now. Then it stays there:
    ; the next try goes on from here, and else the record names it for the next setup.
    Push "$evbGone"
    Push "$evbGone"
    Call evbRunsIn
    Pop $R0
    ${if} $R0 != "true"
      Rename "$evbGone" "$INSTDIR"
    ${endIf}
  ${endIf}
  evbHeld:
  ; A virus scanner can hold a file for a while.
  IntOp $R1 $R1 + 1
  ${if} $R1 < 15
    Sleep 1000
    Goto evbMove
  ${endIf}
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$(appCannotBeClosed)$\r$\n$\r$\n$(evbElsewhere)" /SD IDCANCEL IDRETRY evbMove
  StrCpy $evbExit ${EVB_IN_USE}
  Goto evbStop

  evbNotArmed:
  !insertmacro evbNotPrepared
  Goto evbStop

  evbUnpackFailed:
  ; Is there room for what is still missing? In megabytes: NSIS counts to 2^31.
  SectionGetSize ${INSTALL_SECTION_ID} $R1
  ${GetSize} "$evbStage" "/S=0K" $R0 $R2 $R3
  IntOp $R1 $R1 - $R0
  IntOp $R1 $R1 / 1024
  Push "$INSTDIR"
  Call GetFileParent
  Pop $R2
  StrCpy $R2 "$R2\"
  System::Call 'kernel32::GetDiskFreeSpaceEx(t R2, *l .R3, p 0, p 0) i .R4'
  ${if} $R4 != 0
    System::Int64Op $R3 / 1048576
    Pop $R3
    ${if} $R3 <= $R1
    ${orIf} $R3 < 1
      StrCpy $evbExit ${EVB_DISK_FULL}
    ${endIf}
  ${endIf}

  evbDamaged:
  MessageBox MB_OK|MB_ICONEXCLAMATION "$(decompressionFailed)" /SD IDOK

  evbStop:
  !insertmacro evbEndSetup

  evbMoved:
  ; It named the version that has just gone.
  DeleteRegValue SHELL_CONTEXT "${EVB_REPAIR_KEY}" Damaged
  ; Every file was written through before the move. This writes the move itself. Not
  ; through the program: an MCP proxy can run from it again, and Windows then refuses.
  !insertmacro evbFlushFile "$INSTDIR\${UNINSTALL_FILENAME}"
  !insertmacro evbAwaitPackage
  !insertmacro evbProve "$INSTDIR"
  ${if} $evbProven == "false"
    ${ifNot} ${FileExists} "$evbAside"
      ; Nothing was replaced here, and nothing is registered yet.
      !insertmacro evbTakeAway
    ${endIf}
    !insertmacro evbTakeBack
    Goto evbDamaged
  ${endIf}

  ; The new version takes over the entries. Shortcuts to another folder are made anew.
  ${if} $evbOldElsewhere == "true"
    StrCpy $keepShortcuts "false"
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
; Sets $evbHidden to "true" if the version is removed, and to "open" if the app runs.
!macro evbRemoveOther ROOT LONGROOT FOLDER
  StrCpy $evbHidden "false"
  StrCpy $R0 "${FOLDER}.old-$evbSuffix"
  ReadRegStr $R2 ${ROOT} "${UNINSTALL_REGISTRY_KEY}" UninstallString
  StrCpy $evbFlushed "true"
  ${ifNot} ${FileExists} "$R0"
    !insertmacro evbRecord "${EVB_FOLDERS_KEY}" "$R0" "${FOLDER}"
    Push "${FOLDER}"
    Call evbReceipt
    Pop $R1
    ${if} $R1 == ""
      StrCpy $R1 "unknown"
    ${endIf}
    !insertmacro evbRecord "${EVB_BACK_KEY}" "$R0" "$R1"
    !insertmacro evbFlushRegistry
    ${if} $evbFlushed == "true"
      ; An app that is open again stays where it is. An MCP proxy is ended.
      StrCpy $R3 0
      ${Do}
        Call evbIsRunning
        Pop $R1
        ClearErrors
        ${if} $R1 == "true"
          StrCpy $evbHidden "open"
          SetErrors
          ${ExitDo}
        ${endIf}
        Rename "${FOLDER}" "$R0"
        IntOp $R3 $R3 + 1
        ${if} $R1 != "proxy"
        ${orIf} $R3 >= 15
        ${orIf} ${FileExists} "$R0"
          ${ExitDo}
        ${endIf}
      ${Loop}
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
          ; The function of electron-builder leaves a value of its own on the stack.
          Pop $R2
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
; disk. Otherwise the repair finishes at the next sign-in, or with the next setup.
!macro customAfterReplace
  ; electron-builder has made the new folder the current one, and Windows does not
  ; rename a current folder.
  !insertmacro evbLeaveFolder
  Push "$newDesktopLink"
  Call evbMendShortcut
  Push "$newStartMenuLink"
  Call evbMendShortcut
  ${if} ${FileExists} "$newStartMenuLink"
    !insertmacro evbFlushFile "$newStartMenuLink"
  ${endIf}
  ${if} ${FileExists} "$newDesktopLink"
    !insertmacro evbFlushFile "$newDesktopLink"
  ${endIf}
  ; A shortcut that is not on the disk, for example a read-only one, is no reason to
  ; keep the old version.
  StrCpy $evbFlushed "true"
  !insertmacro evbFlushFile "$INSTDIR\${UNINSTALL_FILENAME}"
  ${if} $installMode == "all"
    !insertmacro evbFlushKey 0x80000002 "${UNINSTALL_REGISTRY_KEY}"
  ${else}
    !insertmacro evbFlushKey 0x80000001 "${UNINSTALL_REGISTRY_KEY}"
  ${endIf}
  !insertmacro evbFlushRegistry
  !insertmacro evbAwaitPackage
  !insertmacro evbProve "$INSTDIR"
  ${if} $evbFlushed == "true"
  ${andIf} $evbProven == "true"
  ${andIf} $evbOldElsewhere == "true"
    !insertmacro evbAccept
    ${if} $evbFlushed == "true"
      !insertmacro evbRemoveOther SHELL_CONTEXT SHELL_CONTEXT $evbOldFolder
      !insertmacro evbRegister $INSTDIR
      StrCpy $evbFlushed "true"
      !insertmacro evbFlushRegistry
    ${endIf}
  ${endIf}
  ${if} $evbFlushed == "true"
  ${andIf} $evbProven == "true"
    ; Before what the other scope says of this folder goes.
    !insertmacro evbAnswerOtherScope
    ${if} $evbFlushed == "true"
      !insertmacro evbForgetOtherScope
    ${endIf}
    ${if} $evbUser != ""
    ${andIf} ${FileExists} "$evbSetup"
      ; Explorer starts it with the rights of the person at the computer. Before
      ; the desktop is there it runs with those of setup, and does nothing.
      ; The person has just started it, so Windows need not ask about it again.
      System::Call 'kernel32::DeleteFile(t "$evbSetup:Zone.Identifier")'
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
    !insertmacro evbAnswerOtherScope
    ${if} $evbFlushed == "true"
      !insertmacro evbForgetRepair
      ; It was about the own record.
      !insertmacro evbForgetProof SHELL_CONTEXT ""
      !insertmacro evbDropEmptyKey SHELL_CONTEXT "${EVB_REPAIR_KEY}"
      !insertmacro evbFlushRegistry
    ${else}
      !insertmacro evbGiveUp
    ${endIf}
    ${if} $evbOldElsewhere == "true"
    ${andIf} $evbHidden == "open"
      ; It is whole. The next setup removes it.
      !insertmacro evbRecord "${EVB_REPAIR_KEY}" Other "$evbOldFolder"
      !insertmacro evbFlushRegistry
    ${endIf}
  ${else}
    ${if} $evbProven == "false"
      ; The app does not start, and setup has not succeeded. Without an old version in
      ; this folder the damaged one stays registered until setup runs again.
      ${if} $evbOldElsewhere == "true"
        ; The version in the other folder is as it was. The entries lead to it again,
        ; before the damaged one goes.
        ; Not if a registered version returns to this folder: then the other one is only
        ; still there because it was open.
        ${if} ${FileExists} "$evbAside"
          !insertmacro evbTakeBack
          !insertmacro evbProve "$INSTDIR"
        ${endIf}
        ${if} $evbProven == "false"
        ${orIf} $evbOwnRegistered == "false"
          !insertmacro evbRegister $evbOldFolder
          !insertmacro evbReturnEntries
          !insertmacro evbFlushRegistry
        ${endIf}
        ${if} $evbProven == "false"
        ${andIfNot} ${FileExists} "$evbAside"
          !insertmacro evbTakeAway
        ${endIf}
      ${else}
        !insertmacro evbTakeBack
      ${endIf}
      MessageBox MB_OK|MB_ICONEXCLAMATION "$(decompressionFailed)" /SD IDOK
      !insertmacro evbEndSetup
    ${endIf}
    ; Only a flush has failed.
    !insertmacro evbAccept
    !insertmacro evbGiveUp
  ${endIf}
!macroend

; The launcher starts setup as \\?\C:\... or \\?\UNC\server\... At sign-in Windows
; uses up an entry with such a path and starts nothing. $evbSetup is the plain path, with
; fewer than 260 characters. Where the plain name leads to another file or to none, as
; for a volume without a letter or a folder that ends in a dot, the path stays, and
; evbArm writes no entry.
!macro evbPlainPath
  StrCpy $evbSetup $EXEPATH
  StrCpy $R0 $evbSetup 4
  ${if} $R0 == "\\?\"
    StrCpy $R1 $evbSetup
    StrLen $R0 $R1
    ${if} $R0 >= 264
      GetFullPathName /SHORT $R1 $R1
    ${endIf}
    StrCpy $R0 $R1 8
    StrCpy $R2 $R1 2 5
    ${if} $R0 == "\\?\UNC\"
      StrCpy $R1 $R1 "" 8
      StrCpy $R1 "\\$R1"
    ${elseif} $R2 == ":\"
      StrCpy $R0 $R1 4
      ${if} $R0 == "\\?\"
        StrCpy $R1 $R1 "" 4
      ${endIf}
    ${endIf}
    Push $evbSetup
    Call evbRealPath
    Pop $R0
    Push $R1
    Call evbRealPath
    Pop $R2
    ${if} $R0 != ""
    ${andIf} $R0 == $R2
      StrCpy $evbSetup $R1
    ${endIf}
  ${endIf}
!macroend

; Runs before setup decides on a scope or waits for another setup.
!macro preInit
  !ifndef BUILD_UNINSTALLER
    !insertmacro evbPlainPath
    ${GetParameters} $R0
    ClearErrors
    ${GetOptions} $R0 "--evb-unfinished" $R1
    ${ifNot} ${errors}
      !insertmacro evbShowUnfinished
      !insertmacro quitSuccess
    ${endIf}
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
