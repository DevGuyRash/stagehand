package stagehand.agent;

import java.lang.classfile.ClassFile;
import java.lang.classfile.ClassModel;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.zip.ZipEntry;
import java.util.zip.ZipFile;

/**
 * Fits every class of the installed game the agent would change, as a fixed-clock lab game with no display would, without starting the
 * game, and checks each result with the JDK's own class-file verifier. Run with the game's jar on the class path:
 * `java -cp stagehand-agent.jar:projectzomboid.jar stagehand.agent.Check projectzomboid.jar`. Exits 0 when the frame
 * timing, the frame rate, Lua and the frame's pixel writes were fitted, every changed class verified and none of them
 * still writes pixels, 1 otherwise.
 */
public final class Check {
    private Check() {}

    public static void main(String[] args) throws Exception {
        List<String> fitted = new ArrayList<>();
        List<String> failed = new ArrayList<>();
        try (ZipFile zip = new ZipFile(args[0])) {
            for (ZipEntry entry : Collections.list(zip.entries())) {
                String file = entry.getName();
                if (!file.endsWith(".class")) continue;
                String name = file.substring(0, file.length() - ".class".length());
                byte[] bytes = zip.getInputStream(entry).readAllBytes();
                byte[] out;
                try {
                    out = Agent.fit(name, bytes, true, true, true);
                } catch (Throwable t) {
                    failed.add(name + ": refused: " + t);
                    continue;
                }
                if (out == null) continue;
                ClassModel model = ClassFile.of().parse(out);
                var errors = ClassFile.of().verify(model);
                long writes = Agent.pixelWrites(model);
                if (!errors.isEmpty()) failed.add(name + ": does not verify: " + errors.get(0).getMessage());
                else if (writes > 0) failed.add(name + ": still writes pixels with no display (" + writes + (writes == 1 ? " call)" : " calls)"));
                else if (Agent.rollsIn(model) > 0) failed.add(name + ": still rolls its own chance with dice on");
                else fitted.add(name);
            }
        }
        for (String name : fitted) System.out.println("fitted " + name);
        for (String why : failed) System.out.println("FAILED " + why);
        List<String> needed = new ArrayList<>(List.of("zombie/FPSTracking", "zombie/GameWindow", Agent.SETTINGS, "zombie/Lua/LuaManager",
            Agent.LUA_GLOBALS, Agent.LOADING));
        needed.addAll(Agent.PIXEL_WRITERS);
        needed.addAll(Agent.WORKERS.keySet());
        needed.add(Agent.SEEDS);
        needed.add(Agent.GENERATORS);
        boolean whole = fitted.containsAll(needed) && failed.isEmpty();
        System.out.println((whole ? "verified " : "incomplete: ") + fitted.size() + " classes fitted, " + failed.size() + " failed");
        System.exit(whole ? 0 : 1);
    }
}
