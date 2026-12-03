set pagination off
set confirm off
set print thread-events off
set debuginfod enabled off
set disable-randomization off
set language rust
python
import gdb
class CountEntries(gdb.Breakpoint):
    def stop(self):
        try:
            obj = gdb.parse_and_eval("self")
            if obj.type.code in (gdb.TYPE_CODE_PTR, gdb.TYPE_CODE_REF):
                obj = obj.dereference()
            val = obj["entries"]
            chain = "self.entries"
            for _ in range(10):
                fields = [f.name for f in val.type.strip_typedefs().fields() if f.name]
                gdb.write("cache_layout " + chain + " " + ",".join(fields) + "\n")
                if "items" in fields:
                    gdb.write("after_missing_archive_raw_entries=%s\n" % val["items"])
                    return False
                next_field = next((f for f in ("data","value","base","table","inner") if f in fields),None)
                if next_field is None:
                    return False
                val = val[next_field]
                chain += "." + next_field
        except gdb.error as e:
            gdb.write("read error: %s\n" % e)
        return False
CountEntries("src/sandbox/container/dumps.rs:850", internal=True)
end
run --exact sandbox::container::dumps::tests::a_failed_unpack_is_retried --nocapture
