#!/usr/bin/env python3
# The value-blind secret probe (P6 Task 3b). It answers "is the value of this secret in these
# Gradle artifacts or processes?" with booleans only, so an agent can check real keys without
# ever seeing them. Run it with `python3 -I` (it refuses otherwise); standard library only;
# macOS and Linux. `--help` prints the interface, the exit codes and what is not covered.
#
# Only variable names cross argv. With SIGINT, SIGTERM and the stop signals blocked, each value
# is read from this process's own environment into memory, wiped from the environment block the
# kernel shows other processes (`ps -E`, /proc/<pid>/environ) and unset; the wipe is then
# verified against the kernel's view, and a wipe that cannot be shown to have worked aborts the
# run before any subprocess and any row (exit 71). Subprocesses (only `ps`, on macOS) get an
# empty environment; their output is searched in memory and dropped. The probe writes only rows
# `artifact, path, status` to --out and stdout. Every diagnostic written after the values are
# read is checked against them first and suppressed if it holds one.
import sys
import signal

# Blocked until the values are wiped and the wipe verified (T3b-1, S2): every catchable signal,
# so none can end or freeze the process while the kernel still shows a value. Only SIGKILL and
# SIGSTOP cannot be blocked.
GUARDED_SIGNALS = set(signal.valid_signals()) - {signal.SIGKILL, signal.SIGSTOP}
try:
    OLD_SIGNAL_MASK = signal.pthread_sigmask(signal.SIG_BLOCK, GUARDED_SIGNALS)
except BaseException:
    sys.stderr.write("secret-probe: cannot block signals; nothing was read\n")
    sys.exit(70)

import os  # noqa: E402  (already loaded by the interpreter's startup)

EXIT_CLEAN = 0
EXIT_FOUND = 1
EXIT_INCONCLUSIVE = 2
EXIT_USAGE = 64
EXIT_INTERNAL = 70
EXIT_WIPE = 71
EXIT_OUT = 73
EXIT_INTERRUPTED = 130

# Every value read (short ones included). A diagnostic written after they are read is checked
# against them, raw and decoded, and is not written if it holds one (T3b-6).
CAPTURED = []


def diag(text):
    """Writes a fixed diagnostic to stderr unless it holds a captured value. Never raises."""
    try:
        if CAPTURED and holds_any(text, CAPTURED):
            return
        os.write(2, text)
    except BaseException:
        pass


def _last_resort_hook(exc_type, exc, tb):
    # Never format the exception: its message or arguments may hold a value.
    diag(b"secret-probe: internal error (details withheld)\n")
    os._exit(EXIT_INTERNAL)


sys.excepthook = _last_resort_hook
sys.unraisablehook = lambda unraisable: None

if not sys.flags.isolated:
    sys.stderr.write("secret-probe: run it as `python3 -I scripts/secret-probe.py ...`\n")
    sys.exit(EXIT_USAGE)

import errno  # noqa: E402
import fnmatch  # noqa: E402
import html  # noqa: E402
import re  # noqa: E402
import stat  # noqa: E402
import subprocess  # noqa: E402
import time  # noqa: E402
import urllib.parse  # noqa: E402
import zlib  # noqa: E402
import warnings  # noqa: E402

warnings.simplefilter("ignore")

NAME_RE = re.compile(r"[A-Z][A-Z0-9_]{0,63}\Z")
# Variables that steer the probe or its interpreter: never probed (R2, R5).
RESERVED_NAMES = frozenset({"HOME", "PATH", "TMPDIR", "GRADLE_USER_HOME"})
RESERVED_PREFIXES = ("PYTHON", "SECRET_PROBE_TEST")
CONTROL_RE = re.compile(rb"[\x00-\x1f\x7f\\]")  # escaped in a path, so a name cannot forge a row
MAX_NAMES = 32
MIN_VALUE_BYTES = 8
MAX_FILES = 10_000  # per artifact; --max-files N changes it
MAX_FILE_BYTES = 256 << 20
MAX_DIRS = 200_000
MAX_DEPTH = 64
CHUNK = 1 << 20
# The longest encoded form of one value byte the overlap allows for (a named or zero-padded
# numeric entity); an encoded value longer than ENCODED_BYTES_PER_BYTE * len(value) may be missed
# where it crosses a chunk boundary.
ENCODED_BYTES_PER_BYTE = 40
CHILD_TIMEOUT = 60
PROC_CAP = 64 << 20  # one process's cmdline, environ or ps output; SECRET_PROBE_TEST_READ_CAP
LISTING_CAP = 256 << 20  # macOS: the whole process list
GZIP_MAGIC = b"\x1f\x8b"
DAEMON_CLASS = b"org.gradle.launcher.daemon.bootstrap.GradleDaemon"
KOTLIN_DAEMON_CLASS = b"org.jetbrains.kotlin.daemon.KotlinCompileDaemon"
# A command line is a Java process's when its executable is named `java` or it carries a JVM
# class-path option (a launcher such as a Gradle worker or a Kotlin daemon always does).
JVM_OPTIONS = (b" -cp ", b" -classpath ", b" --class-path ", b" -jar ")
MAX_FILES_RE = re.compile(r"[1-9][0-9]{0,8}\Z")
PS_CANDIDATES = ("/bin/ps", "/usr/bin/ps")
WITHHELD_PATH = b"<path withheld: it holds the value>"
WITHHELD_ROW = b"-, <row withheld: it holds the value>, inconclusive\n"

USAGE = """\
usage: python3 -I scripts/secret-probe.py --names NAME[,NAME...] --gradle-home DIR
       [--project DIR]... [--console FILE...] [--no-daemons] [--max-files N] --out FILE

Names are environment variable names (^[A-Z][A-Z0-9_]{0,63}$), never values: run it as
`hostler run --secret NAME=NAME... -- python3 -I scripts/secret-probe.py --names NAME...`.
HOME, PATH, TMPDIR, GRADLE_USER_HOME, PYTHON* and SECRET_PROBE_TEST* cannot be probed.
--gradle-home is required (no default; pass ~/.gradle explicitly). It searches, for each value:
the command lines of this user's processes; the environment each Java process of this user
whose command line names the Gradle home was started with (rows gradle-daemon, kotlin-daemon,
java-process; --no-daemons skips them); <gradle-home>/daemon/*/
daemon-*.out.log; <gradle-home>/caches/build-cache-*/** (gzip entries gunzipped);
<project>/.gradle/configuration-cache/**, <project>/**/build/test-results/** and
<project>/**/build/reports/**; and each --console file. Symlinks are never followed. --out is
written only after everything was read, and is refused when it is a symlink, has other hard
links, is a --console file or lies inside the Gradle home or a project. Each artifact searches
at most N files (--max-files, default 10000); the rest of it is inconclusive.

Output: rows `artifact, path, status`, to --out (0600) and stdout; status `present: true [NAMES]`,
`present: false`, or a word such as unset, refused, unreadable, gone, missing, error, skipped.

Exit codes: 0 clean (every value searched everywhere, none found); 1 found (some row is
`present: true`); 2 inconclusive (nothing found, but a name was unset or refused, or something
could not be searched: unreadable, error, a cap or limit, a named input missing); 64 usage
error (a refused --out included); 70 internal error; 71 the environment could not be shown to
be cleared (nothing was searched); 73 --out cannot be written; 130 interrupted.

Covered forms of a value: its raw bytes; JSON escapes (\\" \\\\ \\/ \\b \\f \\n \\r \\t and \\uXXXX of
any character, surrogate pairs included); XML/HTML named, decimal and hex numeric entities;
percent-encoding in upper or lower case; gzip in the build cache. Not covered: base64, hex dumps,
other encodings (UTF-16 and the like), other compression (.zip, .jar, a .gz outside the build
cache), a value split across lines, nested encodings (say JSON inside HTML), `+` for a space,
the encrypted Gradle configuration cache (Gradle 8.1+), a daemon's environment changed after it
started, and memory. Values shorter than 8 bytes are refused (never searched).
"""

O_DIR = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC
O_FILE = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC


class Usage(Exception):
    """A usage error. Its text is one of the fixed messages below, never an argument."""


class Help(Exception):
    """--help was asked for."""


class ProbeError(Exception):
    """A failure inside one artifact; reported as a fixed status, never with its cause."""


class WipeFailed(Exception):
    """The environment block could not be shown to be cleared."""


class Gone(Exception):
    """The process ended (ENOENT or ESRCH)."""


class Truncated(Exception):
    """A read of one process's data reached its cap: the rest was not seen (S1)."""


class HookCollision(Exception):
    """A test hook's path or executable holds a captured value (S3)."""


# ---------------------------------------------------------------------------------------------
# Decoded forms (T3b-5)

_JSON_RE = re.compile(
    rb"\\u([dD][89abAB][0-9a-fA-F]{2})\\u([dD][c-fC-F][0-9a-fA-F]{2})"
    rb"|\\u([0-9a-fA-F]{4})"
    rb'|\\(["\\/bfnrt])'
)
_JSON_SHORT = {b'"': b'"', b"\\": b"\\", b"/": b"/", b"b": b"\b", b"f": b"\f", b"n": b"\n",
               b"r": b"\r", b"t": b"\t"}


def _json_sub(m):
    if m.group(1):
        hi, lo = int(m.group(1), 16), int(m.group(2), 16)
        return chr(0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)).encode("utf-8")
    if m.group(3):
        return chr(int(m.group(3), 16)).encode("utf-8", "surrogatepass")
    return _JSON_SHORT[m.group(4)]


def decoded_forms(data):
    """`data` raw, JSON-unescaped, HTML/XML-unescaped and percent-decoded (each when it can
    differ). Each form is decoded from the raw bytes, never from another form."""
    forms = [data]
    if b"\\" in data:
        forms.append(_JSON_RE.sub(_json_sub, data))
    if b"&" in data:
        text = data.decode("utf-8", "surrogateescape")
        forms.append(html.unescape(text).encode("utf-8", "surrogateescape"))
    if b"%" in data:
        forms.append(urllib.parse.unquote_to_bytes(data))
    return forms


def holds_any(data, values):
    """True when any of `values` is in any decoded form of `data`."""
    try:
        forms = decoded_forms(data)
    except BaseException:
        return True  # cannot tell: treat as holding (callers then withhold)
    return any(v in f for v in values for f in forms)


# ---------------------------------------------------------------------------------------------
# Arguments


def parse_args(argv):
    opts = {"names": [], "gradle_home": None, "projects": [], "consoles": [], "out": None,
            "daemons": True, "max_files": MAX_FILES}
    i = 0

    def value_of(inline):
        nonlocal i
        if inline is not None:
            v = inline
        else:
            i += 1
            if i >= len(argv):
                raise Usage("an option is missing its argument")
            v = argv[i]
        if v == "":
            raise Usage("an option's argument is empty")
        return v

    while i < len(argv):
        arg = argv[i]
        opt, inline = arg, None
        if arg.startswith("--") and "=" in arg:
            opt, inline = arg.split("=", 1)
        if opt in ("-h", "--help") and inline is None:
            raise Help()
        if opt == "--names":
            for name in value_of(inline).split(","):
                if not NAME_RE.match(name):
                    raise Usage("a name must match ^[A-Z][A-Z0-9_]{0,63}$ (names only, never values)")
                if name in RESERVED_NAMES or name.startswith(RESERVED_PREFIXES):
                    raise Usage("HOME, PATH, TMPDIR, GRADLE_USER_HOME, PYTHON* and SECRET_PROBE_TEST* "
                                "steer the probe and cannot be probed")
                if name not in opts["names"]:
                    opts["names"].append(name)
        elif opt == "--gradle-home":
            if opts["gradle_home"] is not None:
                raise Usage("--gradle-home is given twice")
            opts["gradle_home"] = value_of(inline)
        elif opt == "--max-files":
            v = value_of(inline)
            if not MAX_FILES_RE.match(v):
                raise Usage("--max-files takes a positive whole number (at most 9 digits)")
            opts["max_files"] = int(v)
        elif opt == "--project":
            opts["projects"].append(value_of(inline))
        elif opt == "--out":
            if opts["out"] is not None:
                raise Usage("--out is given twice")
            opts["out"] = value_of(inline)
        elif opt == "--no-daemons" and inline is None:
            opts["daemons"] = False
        elif opt == "--console":
            opts["consoles"].append(value_of(inline))
            if inline is None:
                while i + 1 < len(argv) and not argv[i + 1].startswith("--"):
                    i += 1
                    if argv[i] == "":
                        raise Usage("an option's argument is empty")
                    opts["consoles"].append(argv[i])
        else:
            raise Usage("unknown option or stray argument (not echoed)")
        i += 1
    if not opts["names"]:
        raise Usage("--names is required")
    if len(opts["names"]) > MAX_NAMES:
        raise Usage("at most 32 names")
    if opts["out"] is None:
        raise Usage("--out is required")
    if opts["gradle_home"] is None:
        raise Usage("--gradle-home is required (there is no default; pass ~/.gradle explicitly)")
    return opts


# ---------------------------------------------------------------------------------------------
# Test hooks (inert unless their variable is set; none of them sees or writes a value)


class Hooks:
    """Read once, before the values are captured, and only when SECRET_PROBE_TEST=1 (R2); no
    name in the SECRET_PROBE_TEST namespace is accepted by --names, so a hook can never be a
    probed value."""

    def __init__(self):
        env = os.environ if os.environ.get("SECRET_PROBE_TEST") == "1" else {}
        self.pause = env.get("SECRET_PROBE_TEST_PAUSE") or None
        self.raise_after_values = env.get("SECRET_PROBE_TEST_RAISE") == "1"
        self.wipe = env.get("SECRET_PROBE_TEST_WIPE") or None  # "skip" or "raise"
        self.ps = env.get("SECRET_PROBE_TEST_PS") or None  # a stand-in for /bin/ps
        self.deny = set()  # {("env"|"cmd", pid)}: read as if permission were denied
        for item in (env.get("SECRET_PROBE_TEST_DENY") or "").split(","):
            what, _, pid = item.partition(":")
            if what in ("env", "cmd") and pid.isdigit():
                self.deny.add((what, int(pid)))
        # Directory entries whose classification fails as if with EACCES (R4).
        self.statfail = {n for n in (env.get("SECRET_PROBE_TEST_STATFAIL") or "").split(",") if n}
        # A smaller cap for one process's data (S1).
        cap = env.get("SECRET_PROBE_TEST_READ_CAP") or ""
        self.read_cap = int(cap) if MAX_FILES_RE.match(cap) else PROC_CAP
        self.seq = 0

    def paths(self):
        """Every path or executable a hook would create or run (S3)."""
        out = []
        if self.pause:
            out += [self.pause, self.pause + ".at", self.pause + ".at.tmp"]
        if self.ps:
            out.append(self.ps)
        return out

    def denied(self, what, pid):
        return (what, pid) in self.deny

    def checkpoint(self, kind, info=""):
        """Holds the probe at `kind` until the pause file holds this checkpoint's number.

        The probe writes `<seq> <kind> <info>` (a pid or a count at most) to `<pause>.at`; the
        test samples the processes, then writes `<seq>` to the pause file. A missing pause file
        ends pausing.
        """
        if not self.pause:
            return
        self.seq += 1
        at = self.pause + ".at"
        try:
            fd = os.open(at + ".tmp", os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW, 0o600)
            try:
                os.write(fd, ("%d %s %s\n" % (self.seq, kind, info)).encode("ascii"))
            finally:
                os.close(fd)
            os.replace(at + ".tmp", at)
        except OSError:
            self.pause = None
            return
        deadline = time.monotonic() + 120
        while time.monotonic() < deadline:
            try:
                with open(self.pause, "rb") as f:
                    if f.read(64).strip() == str(self.seq).encode("ascii"):
                        return
            except OSError:
                self.pause = None
                return
            time.sleep(0.02)
        self.pause = None


HOOKS = None


# ---------------------------------------------------------------------------------------------
# Values: read, wipe, verify, unset (T3b-1)


def _environ_array():
    import ctypes

    libc = ctypes.CDLL(None)
    if sys.platform == "darwin":
        getter = libc._NSGetEnviron
        getter.restype = ctypes.POINTER(ctypes.POINTER(ctypes.c_void_p))
        return ctypes, getter().contents
    return ctypes, ctypes.POINTER(ctypes.c_void_p).in_dll(libc, "environ")


def wipe_initial_environment(keys):
    """Zeroes the value of each `NAME=value` in the environment block the process started with.

    `ps -E` (macOS) and /proc/<pid>/environ (Linux) show that block, not os.environ. Returns
    True when the walk over the block ended normally; the caller verifies the result.
    """
    try:
        if HOOKS.wipe == "raise":
            raise OSError(errno.EFAULT, "test hook")
        ctypes, envp = _environ_array()
        prefixes = [k + b"=" for k in keys]
        for i in range(1_000_000):
            addr = envp[i]
            if not addr:
                return True
            entry = ctypes.string_at(addr)
            for prefix in prefixes:
                if entry.startswith(prefix) and len(entry) > len(prefix) and HOOKS.wipe != "skip":
                    ctypes.memset(addr + len(prefix), 0, len(entry) - len(prefix))
            del entry
        return False
    except BaseException:
        return False


def kernel_environment_view():
    """The argument and environment block of this process as other processes read it, or None."""
    try:
        if sys.platform.startswith("linux"):
            return read_proc(os.getpid(), "environ")
        if sys.platform == "darwin":
            import ctypes

            libc = ctypes.CDLL(None)
            argmax = ctypes.c_int(0)
            isize = ctypes.c_size_t(ctypes.sizeof(argmax))
            if libc.sysctlbyname(b"kern.argmax", ctypes.byref(argmax), ctypes.byref(isize),
                                 None, 0) != 0 or argmax.value <= 0:
                return None
            size = ctypes.c_size_t(argmax.value)  # a larger buffer makes the call fail
            buf = ctypes.create_string_buffer(size.value)
            mib = (ctypes.c_int * 3)(1, 49, os.getpid())  # CTL_KERN, KERN_PROCARGS2
            if libc.sysctl(mib, 3, buf, ctypes.byref(size), None, 0) != 0 or size.value == 0:
                return None
            return buf.raw[:size.value]
    except BaseException:
        return None
    return None


def verify_wiped(keys, searched):
    """True when the kernel's view of this process shows no named variable with a value and no
    searchable value anywhere (in another variable or in argv, say)."""
    view = kernel_environment_view()
    if not view:
        return False
    prefixes = [k + b"=" for k in keys]
    for entry in view.split(b"\0"):
        for prefix in prefixes:
            if entry.startswith(prefix) and len(entry) > len(prefix):
                return False
    ok = not any(v in view for v in searched)
    del view
    return ok


def capture(names):
    """({name: value}, env rows), with every named variable wiped and unset. Raises WipeFailed.
    Runs with the guarded signals blocked."""
    values, rows = {}, []
    keys = [n.encode("ascii") for n in names]
    for name, key in zip(names, keys):
        v = os.environb.get(key)
        if v:
            CAPTURED.append(v)
        if not v:
            rows.append((name, "-", "unset"))
        elif len(v) < MIN_VALUE_BYTES:
            rows.append((name, "-", "refused: shorter than 8 bytes"))
        else:
            values[name] = v
        del v
    # No hook may create a file or run a program whose path holds a value (S3).
    if CAPTURED and any(holds_any(os.fsencode(p), CAPTURED) for p in HOOKS.paths()):
        raise HookCollision()
    HOOKS.checkpoint("critical", str(os.getpid()))
    wiped = wipe_initial_environment(keys)
    for key in keys:
        os.environb.pop(key, None)
        try:
            os.unsetenv(key)
        except OSError:
            wiped = False
    if not wiped or not verify_wiped(keys, list(values.values())):
        raise WipeFailed()
    return values, rows


# ---------------------------------------------------------------------------------------------
# Searching

# Status words and whether each makes the run inconclusive.
UNSET = ("unset", True)
REFUSED = ("refused: shorter than 8 bytes", True)
UNREADABLE = ("unreadable", True)
ERROR = ("error", True)
GONE = ("gone", False)
MISSING = ("missing", False)
MISSING_NAMED = ("missing", True)
SYMLINK = ("skipped: symlink", False)
SYMLINK_NAMED = ("skipped: symlink", True)
SPECIAL = ("skipped: not a regular file", False)
NOT_DIR = ("skipped: not a directory", True)
NONE_FOUND = ("none found", False)
SKIPPED = ("skipped", False)
LIMIT_REACHED = ("skipped: the file limit was reached", True)
LIMIT_DIRS = ("limit: 200000 directories, the rest not searched", True)
TOO_DEEP = ("skipped: deeper than 64 levels", True)
CAPPED = ", searched the first 256 MiB"


def os_status(e):
    if e.errno in (errno.ENOENT, errno.ESRCH):
        return GONE
    if e.errno in (errno.EACCES, errno.EPERM):
        return UNREADABLE
    return ERROR


class Probe:
    def __init__(self, names, values, max_files=MAX_FILES):
        self.names = names
        by_value = {}
        for name in names:
            if name in values:
                by_value.setdefault(values[name], set()).add(name)
        self.needles = [(v, frozenset(ns)) for v, ns in by_value.items()]
        longest = max((len(v) for v, _ in self.needles), default=0)
        self.overlap = longest * ENCODED_BYTES_PER_BYTE
        # Budgets per artifact (`daemon-log`, `build-cache`, `config-cache`, `test-results`,
        # `reports`, `console`; `project-walk` for the directories visited to find build
        # outputs): one artifact that overflows never takes another's budget.
        self.max_files = max_files
        self.files = {}
        self.dirs = {}
        self.full = set()
        self.malformed = False
        # Rows: (artifact, path, status pair or None for a presence row, names found, suffix).
        self.rows = []

    # -- budgets --

    def take_file(self, artifact):
        """True when `artifact` may search one more file; False (and full) once it may not."""
        if artifact in self.full or self.files.get(artifact, 0) >= self.max_files:
            self.full.add(artifact)
            return False
        self.files[artifact] = self.files.get(artifact, 0) + 1
        return True

    def take_dir(self, artifact):
        if artifact in self.full:
            return False
        self.dirs[artifact] = self.dirs.get(artifact, 0) + 1
        if self.dirs[artifact] > MAX_DIRS:
            self.full.add(artifact)
            return False
        return True

    def limit_files(self):
        return ("limit: %d files, the rest not searched" % self.max_files, True)

    # -- rows --

    def holds(self, data):
        """The names whose value is in `data`, raw or in a covered decoded form."""
        found = set()
        if not self.needles:
            return found
        forms = decoded_forms(data)
        for needle, names in self.needles:
            if any(needle in f for f in forms):
                found |= names
        return found

    def add(self, artifact, path, status=None, found=frozenset(), suffix=""):
        self.rows.append((artifact, path, status, frozenset(found), suffix))

    def presence(self, names):
        if names:
            return "present: true [%s]" % ",".join(n for n in self.names if n in names)
        return "present: false"

    def render(self):
        """(row bytes, any value found, inconclusive). Path and content hits are joined before a
        path that holds a value is withheld (T3b-4)."""
        out, found_any, inconclusive = [], False, False
        for artifact, path, status, found, suffix in self.rows:
            p = os.fsencode(path)
            in_path = self.holds(p)
            names = set(found) | in_path
            if in_path:
                p = WITHHELD_PATH
            p = CONTROL_RE.sub(lambda c: b"\\x%02x" % c.group()[0], p)
            if status is None:
                text = self.presence(names) + suffix
                inconclusive |= suffix == CAPPED
            else:
                text = (self.presence(names) + ", " if names else "") + status[0]
                inconclusive |= status[1]
            found_any |= bool(names)
            line = b"%s, %s, %s\n" % (os.fsencode(artifact), p, text.encode("utf-8"))
            if self.holds(line) or holds_any(line, CAPTURED):
                inconclusive = True
                line = WITHHELD_ROW
                if self.holds(line) or holds_any(line, CAPTURED):
                    continue
            out.append(line)
        return out, found_any, inconclusive

    # -- one file --

    @staticmethod
    def plain_chunks(fd, state):
        """The file's bytes in chunks, at most MAX_FILE_BYTES; state['capped'] when there is more."""
        total = 0
        while total < MAX_FILE_BYTES:
            buf = os.read(fd, min(CHUNK, MAX_FILE_BYTES - total))
            if not buf:
                return
            total += len(buf)
            yield buf
        state["capped"] = bool(os.read(fd, 1))

    @staticmethod
    def gzip_chunks(fd, state):
        """The gunzipped bytes of a gzip file (every member), streamed: at most MAX_FILE_BYTES
        are read and at most MAX_FILE_BYTES produced; reaching either cap sets state['capped'].
        A truncated or corrupt stream raises ProbeError."""
        d = zlib.decompressobj(16 + zlib.MAX_WBITS)
        fed = False
        buf, read_total, out_total = b"", 0, 0
        while True:
            if not buf:
                if read_total >= MAX_FILE_BYTES:
                    state["capped"] = True
                    return
                buf = os.read(fd, min(CHUNK, MAX_FILE_BYTES - read_total))
                read_total += len(buf)
                if not buf:
                    if fed:
                        raise ProbeError()  # truncated
                    return
            room = MAX_FILE_BYTES - out_total
            if room <= 0:
                state["capped"] = True
                return
            try:
                out = d.decompress(buf, min(room, CHUNK))
            except zlib.error:
                raise ProbeError() from None
            fed = True
            buf = d.unconsumed_tail
            if out:
                out_total += len(out)
                yield out
            if d.eof:
                buf = d.unused_data + buf
                d = zlib.decompressobj(16 + zlib.MAX_WBITS)
                fed = False
                while len(buf) < 2:
                    more = os.read(fd, CHUNK) if read_total < MAX_FILE_BYTES else b""
                    read_total += len(more)
                    if not more:
                        break
                    buf += more
                if buf.strip(b"\0") and not buf.startswith(GZIP_MAGIC):
                    raise ProbeError()  # trailing bytes that are not another member
                if not buf.strip(b"\0"):
                    buf = b""

    def search_chunks(self, chunks):
        """Names found in the chunks, searched with an overlap so no match is lost at a boundary."""
        found, tail = set(), b""
        want = len(self.needles and set().union(*(ns for _, ns in self.needles)))
        for buf in chunks:
            hay = tail + buf
            found |= self.holds(hay)
            tail = hay[-self.overlap:] if self.overlap > 0 else b""
            del hay, buf
            if len(found) == want:
                break
        return found

    def search_file(self, name, dir_fd, gz=False):
        """(status pair or None, names found, suffix) for one file, opened without following a
        symlink; with `gz`, a file that starts with the gzip magic is searched gunzipped.
        Never raises."""
        try:
            fd = os.open(name, O_FILE, dir_fd=dir_fd)
        except OSError as e:
            if e.errno == errno.ELOOP:
                return SYMLINK, set(), ""
            return os_status(e), set(), ""
        try:
            st = os.fstat(fd)
            if not stat.S_ISREG(st.st_mode):
                return SPECIAL, set(), ""
            state = {"capped": False}
            chunks = self.plain_chunks(fd, state)
            if gz:
                head = os.read(fd, 2)
                os.lseek(fd, 0, os.SEEK_SET)
                if head == GZIP_MAGIC:
                    chunks = self.gzip_chunks(fd, state)
            found = self.search_chunks(chunks)
            return None, found, CAPPED if state["capped"] else ""
        except OSError as e:
            return (UNREADABLE if e.errno in (errno.EACCES, errno.EPERM) else ERROR), set(), ""
        except Exception:  # never KeyboardInterrupt: Ctrl+C ends the run (exit 130, no rows)
            return ERROR, set(), ""
        finally:
            os.close(fd)

    # -- roots and walks --

    def open_root(self, path, named):
        """(dir fd, None) or (None, status pair). `named`: given on the command line, so a root
        that is missing or a symlink makes the run inconclusive."""
        try:
            st = os.lstat(path)
        except OSError as e:
            if e.errno in (errno.ENOENT, errno.ENOTDIR):
                return None, MISSING_NAMED if named else MISSING
            return None, os_status(e)
        if stat.S_ISLNK(st.st_mode):
            return None, SYMLINK_NAMED if named else SYMLINK
        if not stat.S_ISDIR(st.st_mode):
            return None, NOT_DIR
        try:
            return os.open(path, O_DIR), None
        except OSError as e:
            return None, os_status(e)

    def open_sub(self, name, dir_fd):
        try:
            return os.open(name, O_DIR, dir_fd=dir_fd), None
        except OSError as e:
            if e.errno in (errno.ELOOP, errno.ENOTDIR):
                # macOS says ENOTDIR for a symlink opened with O_NOFOLLOW | O_DIRECTORY.
                try:
                    if stat.S_ISLNK(os.lstat(name, dir_fd=dir_fd).st_mode):
                        return None, SYMLINK
                except OSError:
                    pass
                return None, NOT_DIR
            if e.errno == errno.ENOENT:
                return None, MISSING
            return None, os_status(e)

    def entries(self, dir_fd):
        """Sorted [(name, kind)], no symlink followed. kind: 'dir', 'file', 'link', 'special' (a
        FIFO, device or socket, classified as one) or 'unreadable' (its metadata could not be
        read, R4). An entry that vanished meanwhile (ENOENT) is left out."""
        out = []
        with os.scandir(dir_fd) as it:
            for e in it:
                try:
                    if e.name in HOOKS.statfail:
                        raise PermissionError(errno.EACCES, "test hook")
                    if e.is_symlink():
                        kind = "link"
                    elif e.is_dir(follow_symlinks=False):
                        kind = "dir"
                    elif e.is_file(follow_symlinks=False):
                        kind = "file"
                    else:
                        mode = e.stat(follow_symlinks=False).st_mode
                        if stat.S_ISLNK(mode):
                            kind = "link"
                        elif stat.S_ISDIR(mode):
                            kind = "dir"
                        elif stat.S_ISREG(mode):
                            kind = "file"
                        elif (stat.S_ISFIFO(mode) or stat.S_ISCHR(mode) or stat.S_ISBLK(mode)
                              or stat.S_ISSOCK(mode)):
                            kind = "special"
                        else:
                            kind = "unreadable"
                except OSError as err:
                    if os_status(err) == GONE:
                        continue
                    kind = "unreadable"
                out.append((e.name, kind))
        out.sort()
        return out

    def search_tree(self, artifact, dir_fd, path, depth, acc, file_rows, gz=False):
        """Every file under dir_fd. `acc` = [files searched, names found]; `file_rows` gets
        (path, status, found, suffix) for each file that holds a value, has one in its path,
        was capped or could not be searched."""
        if not self.take_dir(artifact):
            if self.dirs.get(artifact, 0) == MAX_DIRS + 1:
                file_rows.append((path, LIMIT_DIRS, set(), ""))
            return
        if depth > MAX_DEPTH:
            file_rows.append((path, TOO_DEEP, set(), ""))
            return
        try:
            listing = self.entries(dir_fd)
        except OSError as e:
            file_rows.append((path, os_status(e), set(), ""))
            return
        for name, kind in listing:
            if artifact in self.full:
                return
            child = os.path.join(path, name)
            if kind == "dir":
                sub, why = self.open_sub(name, dir_fd)
                if sub is None:
                    file_rows.append((child, why, set(), ""))
                    continue
                try:
                    self.search_tree(artifact, sub, child, depth + 1, acc, file_rows, gz)
                finally:
                    os.close(sub)
            elif kind == "link":
                file_rows.append((child, SYMLINK, set(), ""))
            elif kind == "special":
                file_rows.append((child, SPECIAL, set(), ""))
            elif kind == "unreadable":
                file_rows.append((child, UNREADABLE, set(), ""))
            else:
                if not self.take_file(artifact):
                    file_rows.append((path, self.limit_files(), set(), ""))
                    return
                acc[0] += 1
                status, found, suffix = self.search_file(name, dir_fd, gz)
                found = found | self.holds(os.fsencode(child))
                acc[1] |= found
                if found or status is not None or suffix:
                    file_rows.append((child, status, found, suffix))

    def tree_rows(self, artifact, dir_fd, path, gz=False):
        """[row]: one summary row for the tree at dir_fd and one row per notable file in it."""
        if artifact in self.full:
            return [(artifact, path, LIMIT_REACHED, frozenset(), "")]
        acc, file_rows = [0, set()], []
        self.search_tree(artifact, dir_fd, path, 0, acc, file_rows, gz)
        n = acc[0]
        rows = [(artifact, path, None, frozenset(acc[1]), " (%d file%s)" % (n, "" if n == 1 else "s"))]
        return rows + [(artifact, p, s, frozenset(f), x) for p, s, f, x in file_rows]

    def console(self, path):
        """One row for a file named on the command line."""
        if "console" in self.full:
            self.add("console", path, LIMIT_REACHED)
            return
        try:
            st = os.lstat(path)
        except OSError as e:
            if e.errno in (errno.ENOENT, errno.ENOTDIR):
                self.add("console", path, MISSING_NAMED)
            else:
                self.add("console", path, os_status(e) if os_status(e) != GONE else ERROR)
            return
        if stat.S_ISLNK(st.st_mode):
            self.add("console", path, SYMLINK_NAMED)
            return
        if not stat.S_ISREG(st.st_mode):
            self.add("console", path, ("skipped: not a regular file", True))
            return
        if not self.take_file("console"):
            self.add("console", path, self.limit_files())
            return
        status, found, suffix = self.search_file(path, None)
        self.add("console", path, status, found, suffix)

    # -- the artifacts --

    def daemon_logs(self, home, named):
        """<home>/daemon/*/daemon-*.out.log."""
        root = os.path.join(home, "daemon")
        home_fd, why = self.open_root(home, named)
        if home_fd is None:
            self.add("daemon-log", home, why)
            return
        try:
            dfd, why = self.open_sub("daemon", home_fd)
            if dfd is None:
                self.add("daemon-log", root, why)
                return
            try:
                seen = 0
                for version, kind in self.entries(dfd):
                    vpath = os.path.join(root, version)
                    if kind == "link":
                        self.add("daemon-log", vpath, SYMLINK)
                        continue
                    if kind == "unreadable":
                        self.add("daemon-log", vpath, UNREADABLE)
                        continue
                    if kind != "dir":
                        continue
                    vfd, why = self.open_sub(version, dfd)
                    if vfd is None:
                        self.add("daemon-log", vpath, why)
                        continue
                    try:
                        for name, fkind in self.entries(vfd):
                            if not fnmatch.fnmatchcase(name, "daemon-*.out.log"):
                                continue
                            seen += 1
                            fpath = os.path.join(vpath, name)
                            if "daemon-log" in self.full:
                                self.add("daemon-log", fpath, LIMIT_REACHED)
                            elif fkind == "link":
                                self.add("daemon-log", fpath, SYMLINK)
                            elif fkind == "unreadable":
                                self.add("daemon-log", fpath, UNREADABLE)
                            elif fkind != "file":
                                self.add("daemon-log", fpath, SPECIAL)
                            elif not self.take_file("daemon-log"):
                                self.add("daemon-log", fpath, LIMIT_REACHED)
                            else:
                                status, found, suffix = self.search_file(name, vfd)
                                self.add("daemon-log", fpath, status, found, suffix)
                    finally:
                        os.close(vfd)
                if seen == 0:
                    self.add("daemon-log", root, NONE_FOUND)
            finally:
                os.close(dfd)
        except OSError as e:
            self.add("daemon-log", root, os_status(e) if os_status(e) != GONE else ERROR)
        finally:
            os.close(home_fd)

    def build_cache(self, home):
        """<home>/caches/build-cache-*/**, each gzip entry searched gunzipped (P6-L5, B5)."""
        caches = os.path.join(home, "caches")
        home_fd, why = self.open_root(home, True)
        if home_fd is None:
            self.add("build-cache", home, why)
            return
        try:
            cfd, why = self.open_sub("caches", home_fd)
            if cfd is None:
                self.add("build-cache", caches, why)
                return
            try:
                seen = 0
                for name, kind in self.entries(cfd):
                    if not fnmatch.fnmatchcase(name, "build-cache-*"):
                        continue
                    path = os.path.join(caches, name)
                    if kind == "file" or kind == "special":
                        continue  # `build-cache-*/*` names a directory's entries
                    seen += 1
                    if kind == "link":
                        self.add("build-cache", path, SYMLINK)
                        continue
                    if kind == "unreadable":
                        self.add("build-cache", path, UNREADABLE)
                        continue
                    bfd, why = self.open_sub(name, cfd)
                    if bfd is None:
                        self.add("build-cache", path, why)
                        continue
                    try:
                        self.rows.extend(self.tree_rows("build-cache", bfd, path, gz=True))
                    finally:
                        os.close(bfd)
                if seen == 0:
                    self.add("build-cache", caches, NONE_FOUND)
            finally:
                os.close(cfd)
        except OSError:
            self.add("build-cache", caches, ERROR)
        finally:
            os.close(home_fd)

    def configuration_cache(self, project):
        path = os.path.join(project, ".gradle", "configuration-cache")
        pfd, why = self.open_root(project, True)
        if pfd is None:
            self.add("config-cache", project, why)
            return
        try:
            gfd, why = self.open_sub(".gradle", pfd)
            if gfd is None:
                self.add("config-cache", path, why)
                return
            try:
                cfd, why = self.open_sub("configuration-cache", gfd)
                if cfd is None:
                    self.add("config-cache", path, why)
                    return
                try:
                    self.rows.extend(self.tree_rows("config-cache", cfd, path))
                finally:
                    os.close(cfd)
            finally:
                os.close(gfd)
        except OSError:
            self.add("config-cache", path, ERROR)
        finally:
            os.close(pfd)

    def build_outputs(self, project):
        """<project>/**/build/test-results/** and <project>/**/build/reports/**.

        The walk never enters `.git` or `.gradle`, and inside a `build` directory it looks only
        at `test-results` and `reports` (a `build` inside another `build` is not searched).
        """
        found = {"test-results": [], "reports": []}
        pfd, why = self.open_root(project, True)
        if pfd is None:
            self.add("test-results", project, why)
            self.add("reports", project, why)
            return
        try:
            self._walk_for_build(pfd, project, 0, found)
        except OSError:
            found["test-results"].append(("test-results", project, ERROR, frozenset(), ""))
        finally:
            os.close(pfd)
        for kind in ("test-results", "reports"):
            if not found[kind]:
                self.add(kind, project, NONE_FOUND)
            self.rows.extend(found[kind])

    def _walk_for_build(self, dfd, path, depth, found):
        if not self.take_dir("project-walk"):
            if self.dirs.get("project-walk", 0) == MAX_DIRS + 1:
                found["test-results"].append(("test-results", path, LIMIT_DIRS, frozenset(), ""))
            return
        if depth > MAX_DEPTH:
            found["test-results"].append(("test-results", path, TOO_DEEP, frozenset(), ""))
            return
        try:
            listing = self.entries(dfd)
        except OSError as e:
            found["test-results"].append(("test-results", path, os_status(e), frozenset(), ""))
            return
        for name, kind in listing:
            if "project-walk" in self.full:
                return
            if kind == "unreadable":  # it may be a directory with build outputs (R4)
                found["test-results"].append(("test-results", os.path.join(path, name),
                                              UNREADABLE, frozenset(), ""))
                continue
            if kind != "dir" or name in (".git", ".gradle"):
                continue
            sub, why = self.open_sub(name, dfd)
            child = os.path.join(path, name)
            if sub is None:
                if why[1]:
                    found["test-results"].append(("test-results", child, why, frozenset(), ""))
                continue
            try:
                if name == "build":
                    for art in ("test-results", "reports"):
                        apath = os.path.join(child, art)
                        afd, why = self.open_sub(art, sub)
                        if afd is None:
                            if why != MISSING:
                                found[art].append((art, apath, why, frozenset(), ""))
                            continue
                        try:
                            found[art].extend(self.tree_rows(art, afd, apath))
                        finally:
                            os.close(afd)
                else:
                    self._walk_for_build(sub, child, depth + 1, found)
            finally:
                os.close(sub)

    # -- processes (T3b-2) --

    def run_ps(self, args, cap=None):
        """(returncode, stdout bytes) of ps with an empty environment; the output stays here.
        At most `cap` bytes (one process's cap by default) are read: more raises Truncated."""
        cap = HOOKS.read_cap if cap is None else cap
        exe = HOOKS.ps or next((p for p in PS_CANDIDATES if os.path.isfile(p)), None)
        if exe is None:
            raise ProbeError()
        proc = subprocess.Popen([exe] + args, env={}, cwd="/", stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, close_fds=True)
        try:
            HOOKS.checkpoint("child", str(proc.pid))
            out = read_bounded(proc.stdout.fileno(), cap, time.monotonic() + CHILD_TIMEOUT)
            proc.wait(timeout=CHILD_TIMEOUT)
        except Truncated:
            proc.kill()
            proc.wait()
            raise
        except BaseException:
            proc.kill()
            proc.wait()
            raise ProbeError() from None
        finally:
            proc.stdout.close()
        return proc.returncode, out

    @staticmethod
    def alive(pid):
        """True, False (ESRCH) or None (cannot tell)."""
        try:
            os.kill(pid, 0)
            return True
        except ProcessLookupError:
            return False
        except PermissionError:
            return True
        except OSError:
            return None

    def processes(self):
        """[(pid, command line bytes or None when it cannot be read)] of this user's processes,
        found now. A process that ended is left out; one that cannot be read is kept as None."""
        euid = os.geteuid()
        procs = []
        if sys.platform.startswith("linux"):
            for entry in os.listdir("/proc"):
                if not entry.isdigit():
                    continue
                pid = int(entry)
                try:
                    if os.stat("/proc/%d" % pid).st_uid != euid:
                        continue
                except FileNotFoundError:
                    continue
                except OSError:
                    procs.append((pid, None))
                    continue
                try:
                    data = read_proc(pid, "cmdline")
                except Gone:
                    continue
                except (OSError, Truncated):
                    procs.append((pid, None))
                    continue
                if data:  # empty: a zombie or a kernel thread
                    procs.append((pid, data.replace(b"\0", b" ").strip()))
            return sorted(procs, key=lambda p: p[0])
        rc, out = self.run_ps(["-A", "-ww", "-o", "pid=", "-o", "uid=", "-o", "stat=",
                               "-o", "command="], cap=LISTING_CAP)
        if rc != 0:
            raise ProbeError()
        recheck = []
        for line in out.split(b"\n"):
            if not line.strip():
                continue
            parts = line.split(None, 3)
            if len(parts) < 3 or not parts[0].isdigit() or not parts[1].isdigit():
                self.malformed = True  # a process we cannot attribute: inconclusive (R3)
                continue
            pid, uid, state = int(parts[0]), int(parts[1]), parts[2]
            cmd = parts[3].strip() if len(parts) > 3 else b""
            if uid != euid or state.startswith(b"Z"):
                continue
            if HOOKS.denied("cmd", pid) or not cmd or (cmd.startswith(b"(") and cmd.endswith(b")")):
                recheck.append(pid)  # its arguments were not shown (an exec in progress, say)
            else:
                procs.append((pid, cmd))
        del out
        for pid in recheck:
            cmd = self.recheck_command(pid)
            if cmd is not Gone:
                procs.append((pid, cmd))
        return sorted(procs, key=lambda p: p[0])

    def recheck_command(self, pid):
        """macOS: the command line of pid, Gone, or None when it stays unreadable for ~1 s."""
        if HOOKS.denied("cmd", pid):
            return None
        for _ in range(10):
            try:
                rc, out = self.run_ps(["-ww", "-o", "stat=", "-o", "command=", "-p", str(pid)])
            except Truncated:
                return None
            if rc != 0:
                alive = self.alive(pid)
                if alive is False:
                    return Gone
            else:
                state, _, cmd = out.strip().partition(b" ")
                cmd = cmd.strip()
                if state.startswith(b"Z"):
                    return Gone
                if cmd and not (cmd.startswith(b"(") and cmd.endswith(b")")):
                    return cmd
            time.sleep(0.1)
        return None

    def process_environment(self, pid, homes):
        """(status pair or None, names found) for the environment pid was started with. The pid
        must still name the Gradle home, else it is gone (proven by ESRCH) or unreadable."""
        if sys.platform.startswith("linux"):
            try:
                if HOOKS.denied("env", pid):
                    raise PermissionError(errno.EACCES, "test hook")
                cmd = read_proc(pid, "cmdline")
                data = read_proc(pid, "environ")
            except Gone:
                return GONE, set()
            except (OSError, Truncated):
                return UNREADABLE, set()
            if not any(names_path(cmd.replace(b"\0", b" "), h) for h in homes):
                # Not the process listed any more: gone only when the pid is proven gone (R3).
                return (GONE if self.alive(pid) is False else UNREADABLE), set()
            if not data:
                return UNREADABLE, set()
            found = self.holds(data)
            del data
            return None, found
        try:
            if HOOKS.denied("env", pid):
                raise PermissionError(errno.EACCES, "test hook")
            rc1, plain = self.run_ps(["-ww", "-o", "command=", "-p", str(pid)])
            rc2, withenv = self.run_ps(["-E", "-ww", "-o", "command=", "-p", str(pid)])
        except (PermissionError, Truncated):
            return UNREADABLE, set()
        if rc1 != 0 or rc2 != 0:
            return (GONE if self.alive(pid) is False else UNREADABLE), set()
        if not any(names_path(withenv, h) for h in homes) or \
                not any(names_path(plain, h) for h in homes):
            # ps left the command out: gone only when the pid is proven gone (R3).
            return (GONE if self.alive(pid) is False else UNREADABLE), set()
        if withenv.strip() == plain.strip():
            return UNREADABLE, set()  # macOS showed no environment (a platform binary, say)
        found = self.holds(withenv)
        del withenv, plain
        return None, found

    def argv_and_daemons(self, gradle_home, want_daemons):
        try:
            procs = self.processes()
        except Truncated:
            self.add("argv", "processes of this user", UNREADABLE)
            if want_daemons:
                self.add("java-process", "-", UNREADABLE)
            return
        except ProbeError:
            self.add("argv", "processes of this user", ERROR)
            if want_daemons:
                self.add("java-process", "-", ERROR)
            return
        rows, all_found = [], set()
        for pid, cmd in procs:
            if cmd is None:
                rows.append(("argv", str(pid), UNREADABLE, frozenset(), ""))
                continue
            found = self.holds(cmd)
            if found:
                rows.append(("argv", str(pid), None, frozenset(found), ""))
                all_found |= found
        self.add("argv", "processes of this user", None, all_found, " (%d processes)" % len(procs))
        if self.malformed:
            self.add("argv", "ps output", UNREADABLE)
        self.rows.extend(rows)
        if not want_daemons:
            self.add("java-process", "-", SKIPPED)
            return
        homes = [os.fsencode(gradle_home)]
        real = os.fsencode(os.path.realpath(gradle_home))
        if real not in homes:
            homes.append(real)
        # Every Java process of this user whose command line names the Gradle home: Gradle
        # daemons, Kotlin compile daemons, Gradle workers and any other JVM started from it.
        javas = [(pid, java_kind(cmd)) for pid, cmd in procs
                 if cmd is not None and pid != os.getpid() and is_java(cmd)
                 and any(names_path(cmd, h) for h in homes)]
        del procs
        HOOKS.checkpoint("listed", str(len(javas)))
        if not javas:
            self.add("java-process", "-", NONE_FOUND)
            return
        for pid, kind in javas:
            try:
                status, found = self.process_environment(pid, homes)
                self.add(kind, str(pid), status, found)
            except ProbeError:
                self.add(kind, str(pid), ERROR)


def is_java(cmd):
    """A Java process: its executable is named java (or java.exe), or it carries a JVM
    class-path option. A heuristic over the command line, deliberately broad."""
    exe = cmd.split(b" ", 1)[0]
    base = exe.rsplit(b"/", 1)[-1].lower()
    return base in (b"java", b"java.exe") or any(o in b" " + cmd + b" " for o in JVM_OPTIONS)


def java_kind(cmd):
    if DAEMON_CLASS in cmd:
        return "gradle-daemon"
    if KOTLIN_DAEMON_CLASS in cmd:
        return "kotlin-daemon"
    return "java-process"


def names_path(cmd, path):
    """True when `path` occurs in `cmd` as a whole path or a prefix of one: `/home/gh` matches
    `/home/gh/wrapper/x.jar` and `-Dx=/home/gh`, not `/home/gh-other/x.jar`."""
    path = path.rstrip(b"/") or b"/"
    start = 0
    while True:
        i = cmd.find(path, start)
        if i < 0:
            return False
        after = cmd[i + len(path):i + len(path) + 1]
        if after in (b"", b"/", b" ", b":", b";", b",", b'"', b"'", b"\0"):
            return True
        start = i + 1


def read_bounded(fd, cap, deadline):
    """Everything readable from a pipe until EOF; more than `cap` bytes raises Truncated, the
    deadline ProbeError."""
    import selectors

    chunks, total = [], 0
    with selectors.DefaultSelector() as sel:
        sel.register(fd, selectors.EVENT_READ)
        while True:
            left = deadline - time.monotonic()
            if left <= 0:
                raise ProbeError()
            if not sel.select(left):
                continue
            buf = os.read(fd, 1 << 16)
            if not buf:
                return b"".join(chunks)
            chunks.append(buf)
            total += len(buf)
            if total > cap:
                raise Truncated()


def read_proc(pid, what):
    """At most the cap (64 MiB) of /proc/<pid>/<what>. Raises Gone for ENOENT/ESRCH, Truncated
    when there is more than the cap (S1), OSError otherwise."""
    if HOOKS is not None and what == "cmdline" and HOOKS.denied("cmd", pid):
        raise PermissionError(errno.EACCES, "test hook")
    try:
        fd = os.open("/proc/%d/%s" % (pid, what), os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    except OSError as e:
        if e.errno in (errno.ENOENT, errno.ESRCH):
            raise Gone() from None
        raise
    cap = HOOKS.read_cap if HOOKS is not None else PROC_CAP
    try:
        chunks, total = [], 0
        while True:
            try:
                buf = os.read(fd, min(CHUNK, cap + 1 - total))
            except OSError as e:
                if e.errno in (errno.ENOENT, errno.ESRCH):
                    raise Gone() from None
                raise
            if not buf:
                return b"".join(chunks)
            chunks.append(buf)
            total += len(buf)
            if total > cap:
                raise Truncated()
    finally:
        os.close(fd)


# ---------------------------------------------------------------------------------------------


def resolve_paths(opts):
    """Makes every path absolute, from the working directory, before anything is captured."""
    opts["gradle_home"] = os.path.abspath(opts["gradle_home"])
    opts["projects"] = [os.path.abspath(p) for p in opts["projects"]]
    opts["consoles"] = [os.path.abspath(c) for c in opts["consoles"]]
    opts["out"] = os.path.abspath(opts["out"])


def _inside(path, root):
    root = root.rstrip("/") or "/"
    return path == root or path.startswith(root + "/") or root == "/"


def check_out(opts):
    """Refuses an --out that could overwrite an input (R1): a symlink, not a regular file, a
    file with other hard links, the same file as a --console file, or a path inside the Gradle
    home or a --project tree. Raises Usage."""
    out = opts["out"]
    parent = os.path.dirname(out)
    if not os.path.isdir(parent):
        raise Usage("the folder of --out does not exist")
    out_real = os.path.join(os.path.realpath(parent), os.path.basename(out))
    try:
        st = os.lstat(out)
    except FileNotFoundError:
        st = None
    except OSError:
        raise Usage("--out cannot be inspected") from None
    if st is not None:
        if stat.S_ISLNK(st.st_mode):
            raise Usage("--out must not be a symlink")
        if not stat.S_ISREG(st.st_mode):
            raise Usage("--out must be a regular file")
        if st.st_nlink > 1:
            raise Usage("--out has other hard links (it may be an input)")
    for console in opts["consoles"]:
        same = out_real == os.path.realpath(console)
        if not same and st is not None and os.path.lexists(console):
            try:
                same = os.path.samefile(out, console)
            except OSError:
                same = False
        if same:
            raise Usage("--out is one of the --console files")
    for root in [opts["gradle_home"]] + opts["projects"]:
        if _inside(out_real, os.path.realpath(root)) or _inside(out, root):
            raise Usage("--out lies inside a searched tree (--gradle-home or --project)")


def check_test_scratch(opts):
    """With SECRET_PROBE_TEST=1 the Gradle home must lie under $TMPDIR or /tmp, so the test
    hooks can never be active in a real run (S3). Raises Usage."""
    if os.environ.get("SECRET_PROBE_TEST") != "1":
        return
    home = os.path.realpath(opts["gradle_home"])
    roots = {os.path.realpath(r) for r in (os.environ.get("TMPDIR") or "/tmp", "/tmp") if r}
    if not any(r != "/" and _inside(home, r) for r in roots):
        raise Usage("SECRET_PROBE_TEST=1 needs a --gradle-home under $TMPDIR or /tmp")


def write_all(fd, data):
    view = memoryview(data)
    while view:
        n = os.write(fd, view)
        view = view[n:]


def main(argv):
    global HOOKS
    try:
        import resource

        resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    except BaseException:
        pass
    try:
        opts = parse_args(argv)
    except Usage as e:
        sys.stderr.write("secret-probe: %s\n%s" % (e.args[0], USAGE))
        return EXIT_USAGE
    except Help:
        sys.stdout.write(USAGE)
        sys.stdout.flush()
        return EXIT_CLEAN

    # Every path is resolved and --out is checked before the values are captured (R1, R5): no
    # captured value can steer what is searched or where rows go.
    try:
        resolve_paths(opts)
        check_out(opts)
        check_test_scratch(opts)
    except Usage as e:
        sys.stderr.write("secret-probe: %s\n" % e.args[0])
        return EXIT_USAGE
    HOOKS = Hooks()
    try:
        values, env_rows = capture(opts["names"])
    except WipeFailed:
        diag(b"secret-probe: the environment could not be shown to be cleared; nothing searched\n")
        return EXIT_WIPE
    except HookCollision:
        diag(b"secret-probe: a test hook's path holds a value; nothing searched\n")
        return EXIT_WIPE
    # A guarded signal that arrived meanwhile is delivered here (KeyboardInterrupt for SIGINT).
    signal.pthread_sigmask(signal.SIG_SETMASK, OLD_SIGNAL_MASK)
    os.umask(0o077)
    HOOKS.checkpoint("start", str(os.getpid()))
    if HOOKS.raise_after_values and CAPTURED:
        raise RuntimeError(CAPTURED[0])

    probe = Probe(opts["names"], values, opts["max_files"])
    for name, path, word in env_rows:
        probe.add(name, path, UNSET if word == "unset" else REFUSED)
    if probe.needles:
        home = opts["gradle_home"]
        probe.argv_and_daemons(home, opts["daemons"])
        probe.daemon_logs(home, True)
        probe.build_cache(home)
        for project in opts["projects"]:
            probe.configuration_cache(project)
            probe.build_outputs(project)
        for console in opts["consoles"]:
            probe.console(console)
    lines, found_any, inconclusive = probe.render()
    del values, probe
    data = b"".join(lines)
    # --out is created only now, after every input was read (R1).
    HOOKS.checkpoint("scanned")
    try:
        out_fd = os.open(opts["out"], os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW
                         | os.O_CLOEXEC, 0o600)
    except OSError:
        diag(b"secret-probe: cannot write the --out file\n")
        return EXIT_OUT
    try:
        write_all(out_fd, data)
    finally:
        os.close(out_fd)
    write_all(1, data)
    if found_any:
        return EXIT_FOUND
    return EXIT_INCONCLUSIVE if inconclusive else EXIT_CLEAN


def run():
    try:
        code = main(sys.argv[1:])
    except KeyboardInterrupt:
        diag(b"secret-probe: interrupted\n")
        os._exit(EXIT_INTERRUPTED)
    except BaseException:
        # Never format it: an exception's message or arguments may hold a value.
        diag(b"secret-probe: internal error (details withheld)\n")
        os._exit(EXIT_INTERNAL)
    os._exit(code)


if __name__ == "__main__":
    run()
