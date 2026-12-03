set pagination off
set confirm off
set print thread-events off
set debuginfod enabled off
handle SIGTERM nostop noprint pass
python
import gdb, os, time
def lease_path(frame):
    try:
        lease = frame.read_var("self")
        if lease.type.code in (gdb.TYPE_CODE_PTR, gdb.TYPE_CODE_REF):
            lease = lease.dereference()
        value = lease["path"]
        for _ in range(10):
            fields = [f.name for f in value.type.strip_typedefs().fields()]
            if "len" in fields and "buf" in fields:
                size = int(value["len"])
                if not 0 < size < 4096:
                    return "unavailable"
                ptr = value["buf"]
                for _ in range(10):
                    if ptr.type.strip_typedefs().code == gdb.TYPE_CODE_PTR:
                        raw = gdb.selected_inferior().read_memory(int(ptr), size)
                        return bytes(raw).decode("utf8", errors="replace")
                    names = [f.name for f in ptr.type.strip_typedefs().fields()]
                    key = next((n for n in ("ptr","pointer","inner","__0") if n in names),None)
                    if key is None:break
                    ptr = ptr[key]
                break
            if "inner" not in fields:break
            value = value["inner"]
    except Exception:
        pass
    return "unavailable"

class ReturnValue(gdb.FinishBreakpoint):
    def __init__(self, caller, path):
        super().__init__(gdb.newest_frame(), internal=True)
        self.caller = caller
        self.path = path
    def stop(self):
        try:
            value = int(self.return_value)
        except Exception:
            value = int(gdb.parse_and_eval("$al")) & 255
        gdb.write("lazy_value epoch_ns=%d pid=%d thread=%d path=%s caller=%s returned=%d\n" %
                  (time.time_ns(), gdb.selected_inferior().pid, gdb.selected_thread().num,
                   self.path, self.caller, value))
        return False
class LazyLevels(gdb.Breakpoint):
    def stop(self):
        caller = gdb.newest_frame().older()
        ReturnValue(caller.name() if caller else "unknown", lease_path(gdb.newest_frame()))
        return False
LazyLevels(os.environ["LAZY_SYMBOL"], internal=True)
gdb.write("observing has_lazy_levels pid=%d\n" % gdb.selected_inferior().pid)
end
continue
