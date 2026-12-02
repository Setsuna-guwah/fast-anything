// fast-anything: sums the execution samples of flight recordings per frame (class, method, line), streaming,
// so a multi-gigabyte recording never has to be printed as JSON. Generated; run as  java JfrAgg.java OUT FILE...
import java.nio.file.*;
import java.util.*;
import jdk.jfr.consumer.*;

public class JfrAgg {
    public static void main(String[] args) throws Exception {
        Map<String, long[]> counts = new HashMap<>(); // "class\tmethod\tline" -> {own, inclusive}
        long total = 0;
        for (int i = 1; i < args.length; i++) {
            try (var f = new RecordingFile(Path.of(args[i]))) {
                while (f.hasMoreEvents()) {
                    RecordedEvent e = f.readEvent();
                    if (!e.getEventType().getName().equals("jdk.ExecutionSample")) continue;
                    RecordedStackTrace st = e.getStackTrace();
                    if (st == null || st.getFrames().isEmpty()) continue;
                    total++;
                    Set<String> seen = new HashSet<>();
                    boolean top = true;
                    for (RecordedFrame fr : st.getFrames()) {
                        if (!fr.isJavaFrame()) { top = false; continue; }
                        RecordedMethod m = fr.getMethod();
                        String key = m.getType().getName() + "\t" + m.getName() + "\t" + Math.max(0, fr.getLineNumber());
                        long[] c = counts.computeIfAbsent(key, k -> new long[2]);
                        if (top) c[0]++;
                        // shortcut: a recursive method sampled at two different lines counts twice; fine for ranking
                        if (seen.add(key)) c[1]++;
                        top = false;
                    }
                }
            }
        }
        StringBuilder b = new StringBuilder("{\"total\":").append(total).append(",\"frames\":[");
        boolean first = true;
        for (var en : counts.entrySet()) {
            String[] k = en.getKey().split("\t", 3);
            if (!first) b.append(',');
            first = false;
            b.append("{\"class\":").append(q(k[0])).append(",\"method\":").append(q(k[1])).append(",\"line\":").append(k[2])
                .append(",\"own\":").append(en.getValue()[0]).append(",\"incl\":").append(en.getValue()[1]).append('}');
        }
        Files.writeString(Path.of(args[0]), b.append("]}").toString());
    }

    static String q(String s) {
        StringBuilder b = new StringBuilder("\"");
        for (char c : s.toCharArray()) {
            if (c == '"' || c == '\\') b.append('\\').append(c);
            else if (c < 0x20) b.append(String.format("\\u%04x", (int) c));
            else b.append(c);
        }
        return b.append('"').toString();
    }
}
