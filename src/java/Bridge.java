/*PACKAGE*/
/*IMPORTS*/
// fast-anything: calls the verified Rust port of /*ID*/. Generated; remove with  fast-anything disable /*ID*/
// FAST_ANYTHING_DISABLE=1 runs the Java version instead. Add --enable-native-access=ALL-UNNAMED to silence Java's notice.
// The FFM API is reached through reflection: it is a preview API on Java 21, and this way the class compiles for any
// release and runs on Java 21 without --enable-preview (and on 22+ unchanged).
public final class /*CLASS*/ {
    static /*RET*/ type; // the original's return type, read back with reflection
    static final java.lang.reflect.Type TYPE;
    // every handle takes and returns Object, so the calls below are invokeExact
    static final java.lang.invoke.MethodHandle CALL, FREE, CONFINED, CLOSE, ALLOC, ALLOC_LAYOUT, COPY, GET_LONG, REINTERPRET, TO_ARRAY;
    static final Object JAVA_LONG, JAVA_BYTE;
    public static final boolean ON;

    static java.lang.invoke.MethodHandle handle(Class<?> c, String name, Class<?>... params) throws Exception {
        // this class's own lookup: reinterpret is caller-sensitive, which publicLookup() can't reach
        var h = java.lang.invoke.MethodHandles.lookup().unreflect(c.getMethod(name, params));
        return h.asType(h.type().generic());
    }

    static {
        java.lang.reflect.Type t = Object.class;
        java.lang.invoke.MethodHandle c = null, f = null, confined = null, close = null, alloc = null, allocLayout = null,
            copy = null, getLong = null, reinterpret = null, toArray = null;
        Object jlong = null, jbyte = null;
        if (System.getenv("FAST_ANYTHING_DISABLE") == null) {
            try {
                t = /*CLASS*/.class.getDeclaredField("type").getGenericType();
                Class<?> linkerC = Class.forName("java.lang.foreign.Linker"), lookupC = Class.forName("java.lang.foreign.SymbolLookup"),
                    arenaC = Class.forName("java.lang.foreign.Arena"), descC = Class.forName("java.lang.foreign.FunctionDescriptor"),
                    layoutC = Class.forName("java.lang.foreign.MemoryLayout"), valueC = Class.forName("java.lang.foreign.ValueLayout"),
                    segC = Class.forName("java.lang.foreign.MemorySegment"), allocC = Class.forName("java.lang.foreign.SegmentAllocator"),
                    optC = Class.forName("java.lang.foreign.Linker$Option");
                Object address = valueC.getField("ADDRESS").get(null);
                jlong = valueC.getField("JAVA_LONG").get(null);
                jbyte = valueC.getField("JAVA_BYTE").get(null);
                Object linker = linkerC.getMethod("nativeLinker").invoke(null);
                // FAST_ANYTHING_LIB_DIR: where the port's library is on a machine other than the one that built it
                var path = java.nio.file.Path.of(/*LIB*/);
                String dir = System.getenv("FAST_ANYTHING_LIB_DIR");
                if (dir != null) path = java.nio.file.Path.of(dir).resolve(path.getFileName());
                Object lib = lookupC.getMethod("libraryLookup", java.nio.file.Path.class, arenaC)
                    .invoke(null, path, arenaC.getMethod("global").invoke(null));
                var find = lookupC.getMethod("find", String.class);
                var downcall = linkerC.getMethod("downcallHandle", segC, descC, optC.arrayType());
                Object[] callArgs = (Object[]) java.lang.reflect.Array.newInstance(layoutC, 3);
                callArgs[0] = address; callArgs[1] = jlong; callArgs[2] = address;
                Object[] freeArgs = (Object[]) java.lang.reflect.Array.newInstance(layoutC, 2);
                freeArgs[0] = address; freeArgs[1] = jlong;
                Object callDesc = descC.getMethod("of", layoutC, layoutC.arrayType()).invoke(null, address, callArgs);
                Object freeDesc = descC.getMethod("ofVoid", layoutC.arrayType()).invoke(null, (Object) freeArgs);
                Object noOptions = java.lang.reflect.Array.newInstance(optC, 0);
                var cc = (java.lang.invoke.MethodHandle) downcall.invoke(linker, ((java.util.Optional<?>) find.invoke(lib, "fa_call")).orElseThrow(), callDesc, noOptions);
                var ff = (java.lang.invoke.MethodHandle) downcall.invoke(linker, ((java.util.Optional<?>) find.invoke(lib, "fa_free")).orElseThrow(), freeDesc, noOptions);
                confined = handle(arenaC, "ofConfined");
                close = handle(arenaC, "close");
                alloc = handle(allocC, "allocate", long.class);
                allocLayout = handle(allocC, "allocate", layoutC);
                copy = handle(segC, "copy", Object.class, int.class, segC, valueC, long.class, int.class);
                getLong = handle(segC, "get", Class.forName("java.lang.foreign.ValueLayout$OfLong"), long.class);
                reinterpret = handle(segC, "reinterpret", long.class);
                toArray = handle(segC, "toArray", Class.forName("java.lang.foreign.ValueLayout$OfByte"));
                f = ff.asType(ff.type().generic());
                c = cc.asType(cc.type().generic());
            } catch (Throwable e) {
                c = null;
            }
        }
        TYPE = t;
        CALL = c;
        FREE = f;
        CONFINED = confined;
        CLOSE = close;
        ALLOC = alloc;
        ALLOC_LAYOUT = allocLayout;
        COPY = copy;
        GET_LONG = getLong;
        REINTERPRET = reinterpret;
        TO_ARRAY = toArray;
        JAVA_LONG = jlong;
        JAVA_BYTE = jbyte;
        ON = c != null;
    }

    public static Object call(Object[] args) {
        byte[] in = Json.enc(args).getBytes(java.nio.charset.StandardCharsets.UTF_8);
        try {
            Object arena = (Object) CONFINED.invokeExact();
            try {
                Object input = (Object) ALLOC.invokeExact(arena, (Object) (long) Math.max(1, in.length));
                Object ignored = (Object) COPY.invokeExact((Object) in, (Object) 0, input, JAVA_BYTE, (Object) 0L, (Object) in.length);
                Object len = (Object) ALLOC_LAYOUT.invokeExact(arena, JAVA_LONG);
                Object out = (Object) CALL.invokeExact(input, (Object) (long) in.length, len);
                Object n = (Object) GET_LONG.invokeExact(len, JAVA_LONG, (Object) 0L);
                byte[] bytes = (byte[]) (Object) TO_ARRAY.invokeExact((Object) REINTERPRET.invokeExact(out, n), JAVA_BYTE);
                ignored = (Object) FREE.invokeExact(out, n);
                var reply = (java.util.Map<?, ?>) Json.parse(new String(bytes, java.nio.charset.StandardCharsets.UTF_8));
                if (reply.containsKey("error")) throw new RuntimeException("fast-anything: " + reply.get("error"));
                return Json.convert(reply.get("ok"), TYPE);
            } finally {
                Object ignored = (Object) CLOSE.invokeExact(arena);
            }
        } catch (RuntimeException | Error e) {
            throw e;
        } catch (Throwable e) {
            throw new RuntimeException(e);
        }
    }

/*JSON*/
}
