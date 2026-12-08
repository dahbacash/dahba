; Run by the installer right before its own check for a running Dahba.
;
; The app starts this installer for an update and ends itself right after. A wallet that has been
; reading the chain and mining needs a moment to be gone, and the installer's own check gives up on
; a program that is already on its way out: "Failed to kill Dahba. Please close it first then try
; again", and the update did not happen. The same met somebody who closed the app and started the
; installer at once.
;
; So the installer waits for the old program to be gone. If it does not go by itself it is ended:
; without a question in an update the app asked for, after a question when somebody started the
; installer by hand. The check that follows then finds nothing running.
!macro NSIS_HOOK_PREINSTALL
  Push $R7
  Push $R8
  Push $R9
  StrCpy $R7 0 ; 1 once the old program was told to end
  StrCpy $R8 0 ; quarters of a second waited
  ${Do}
    nsis_tauri_utils::FindProcessCurrentUser "${MAINBINARYNAME}.exe"
    Pop $R9
    ${If} $R9 <> 0
      ${ExitDo} ; not running
    ${EndIf}
    ${If} $R8 >= 240
      ${ExitDo} ; a minute: the check below says what is the matter
    ${EndIf}
    ${If} $R7 = 0
      ${If} $UpdateMode = 1
        ; The app is closing by itself: ten seconds for that
        ${If} $R8 >= 40
          StrCpy $R7 1
        ${EndIf}
      ${ElseIf} $R8 >= 12
        ; Started by hand with the app open (three seconds for one that was just closed)
        StrCpy $R7 1
        ${IfNot} ${Silent}
        ${AndIf} $PassiveMode <> 1
          nsis_tauri_utils::StrReplace "$(appRunningOkKill)" "{{product_name}}" "${PRODUCTNAME}"
          Pop $R9
          MessageBox MB_OKCANCEL "$R9" IDOK dahba_close_it
            nsis_tauri_utils::StrReplace "$(appRunning)" "{{product_name}}" "${PRODUCTNAME}"
            Pop $R9
            Abort "$R9"
          dahba_close_it:
        ${EndIf}
      ${EndIf}
      ${If} $R7 = 1
        nsis_tauri_utils::KillProcessCurrentUser "${MAINBINARYNAME}.exe"
        Pop $R9
      ${EndIf}
    ${EndIf}
    Sleep 250
    IntOp $R8 $R8 + 1
  ${Loop}
  ; The program's file stays taken a moment longer than the program is listed: up to ten seconds
  ; until it can be written
  StrCpy $R8 0
  ${DoWhile} $R8 < 40
    ${IfNot} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
      ${ExitDo}
    ${EndIf}
    ClearErrors
    FileOpen $R9 "$INSTDIR\${MAINBINARYNAME}.exe" a
    ${IfNot} ${Errors}
      FileClose $R9
      ${ExitDo}
    ${EndIf}
    Sleep 250
    IntOp $R8 $R8 + 1
  ${Loop}
  ClearErrors
  Pop $R9
  Pop $R8
  Pop $R7
!macroend
