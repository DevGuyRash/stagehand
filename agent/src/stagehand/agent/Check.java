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
 * timing, the frame rate and Lua were fitted and every changed class verified, 1 otherwise.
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
                    out = Agent.fit(name, bytes, true, true);
                } catch (Throwable t) {
                    failed.add(name + ": refused: " + t);
                    continue;
                }
                if (out == null) continue;
                ClassModel model = ClassFile.of().parse(out);
                var errors = ClassFile.of().verify(model);
                if (errors.isEmpty()) fitted.add(name);
                else failed.add(name + ": does not verify: " + errors.get(0).getMessage());
            }
        }
        for (String name : fitted) System.out.println("fitted " + name);
        for (String why : failed) System.out.println("FAILED " + why);
        List<String> needed = List.of("zombie/FPSTracking", "zombie/GameWindow", Agent.SETTINGS, "zombie/Lua/LuaManager",
            Agent.LUA_GLOBALS, Agent.LOADING);
        boolean whole = fitted.containsAll(needed) && failed.isEmpty();
        System.out.println((whole ? "verified " : "incomplete: ") + fitted.size() + " classes fitted, " + failed.size() + " failed");
        System.exit(whole ? 0 : 1);
    }
}
