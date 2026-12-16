# Notepad demo (scripted, no model key)

The planner's reply is fixed (`notepad-sentence.txt`, read by the brain's
`fake:scripted` provider), so the demo needs no key and no network: it types
one sentence into Notepad and ends.

Before a live run: close or save every Notepad tab you care about. Windows 11
opens a new Notepad as a tab in the window you already have, and Private mode
binds to that Notepad process, so its other tabs are captured and the text
goes into whichever tab is active.

```powershell
# 1. The brain with the scripted reply (loopback only; it writes its token).
$env:FREEFALL_FAKE_SCRIPT_FILE = "$PWD\clients\windows\demo\notepad-sentence.txt"
.venv\Scripts\python -m freefall serve --provider fake:scripted --host 127.0.0.1 --port 8765

# 2. Dry run first: the ring and banner show what would happen; nothing is typed.
freefall-windows --mode dry-run --private notepad --text "type a sentence in Notepad" --seconds 30

# 3. Live, only with a person at the keyboard: a consent box asks first
#    (No by default). Esc twice stops; touching the mouse or keyboard pauses.
freefall-windows --mode drive --allow-live-input --private notepad --text "type a sentence in Notepad" --seconds 30
```
