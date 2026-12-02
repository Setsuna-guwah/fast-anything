// fast-anything: records calls to a static method straight from its jar, with no app to run: each line of the seeds
// file is a JSON array of arguments, and FastAnythingRec records (and derives edge cases from) what the method returns.
// Generated; run as  java -cp <jars>:<dir> FastAnythingOracle CLASS METHOD DESCRIPTOR SEEDS
import java.lang.invoke.MethodType;
import java.lang.reflect.*;
import java.nio.file.*;

public class FastAnythingOracle {
    public static void main(String[] a) throws Exception {
        Class<?> c = Class.forName(a[0], false, FastAnythingOracle.class.getClassLoader());
        Method m = null;
        for (Method x : c.getDeclaredMethods()) {
            String desc = MethodType.methodType(x.getReturnType(), x.getParameterTypes()).toMethodDescriptorString();
            if (x.getName().equals(a[1]) && desc.equals(a[2]) && Modifier.isStatic(x.getModifiers())) m = x;
        }
        if (m == null) throw new NoSuchMethodException("static " + a[0] + "." + a[1] + a[2] + " isn't in the classpath");
        m.setAccessible(true);
        final Method method = m;
        Type[] types = m.getGenericParameterTypes();
        int n = 0;
        for (String line : Files.readAllLines(Path.of(a[3]))) {
            if (line.isBlank()) continue;
            java.util.List<?> raw = (java.util.List<?>) FastAnythingRec.Json.parse(line);
            Object[] args = new Object[types.length];
            for (int i = 0; i < types.length; i++) args[i] = FastAnythingRec.Json.convert(raw.get(i), types[i]);
            try {
                FastAnythingRec.record(args, x -> {
                    try {
                        return method.invoke(null, x);
                    } catch (InvocationTargetException e) {
                        if (e.getCause() instanceof RuntimeException r) throw r;
                        if (e.getCause() instanceof Error r) throw r;
                        throw new RuntimeException(e.getCause());
                    } catch (IllegalAccessException e) {
                        throw new RuntimeException(e);
                    }
                });
                n++;
            } catch (RuntimeException | Error e) {
                // recorded as raising: an input the original rejects
            }
        }
        System.out.println("called " + a[0] + "." + a[1] + " " + n + " times");
    }
}
