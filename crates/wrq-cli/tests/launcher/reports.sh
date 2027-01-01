# Sourced by the shell versions used in launcher tests. Report the shell's PID, not Python's.
step() {
    python3 - "$WRQ_ROOT" "$$" "$1" "$2" <<'PY'
import os, sqlite3, sys
from pathlib import Path
root, pid, step, count = sys.argv[1:]
tmp = Path(root) / 'startup.tmp'
db = sqlite3.connect(tmp)
db.execute('CREATE TABLE startup(id INTEGER PRIMARY KEY, pid INTEGER, token TEXT, handover_id TEXT, version TEXT, step TEXT, completed INTEGER, since_ms INTEGER, image_recording TEXT)')
db.execute('INSERT INTO startup VALUES(1,?,?,?,?,?,?,1,NULL)', (pid, os.environ['WRQ_STARTUP_TOKEN'], os.getenv('WRQ_HANDOVER_ID'), os.environ['WRQ_VERSION'], step, None if count == 'null' else int(count)))
db.commit()
db.close()
tmp.replace(Path(root) / 'startup.sqlite')
PY
}
ready() {
    step 'service up' null
}
handover() {
    python3 - "$WRQ_ROOT" "$$" "$1" "$2" <<'PY'
import os, shutil, sqlite3, sys
from pathlib import Path
root, pid, target, identity = sys.argv[1:]
path = Path(root) / 'handover.sqlite'
tmp = path.with_suffix('.tmp')
if os.getenv('WRQ_HANDOVER_ID'):
    shutil.copyfile(path, tmp)
db = sqlite3.connect(tmp)
db.execute('CREATE TABLE IF NOT EXISTS handovers(seq INTEGER PRIMARY KEY, format INTEGER, token TEXT, pid INTEGER, id TEXT UNIQUE, source TEXT, target TEXT, exec_failed TEXT)')
db.execute('INSERT INTO handovers VALUES(NULL,1,?,?,?,?,?,NULL)', (os.environ['WRQ_STARTUP_TOKEN'], pid, identity, os.environ['WRQ_VERSION'], target))
db.commit()
db.close()
tmp.replace(path)
PY
    export WRQ_VERSION="$1" WRQ_HANDOVER_ID="$2"
}
