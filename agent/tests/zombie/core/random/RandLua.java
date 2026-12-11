package zombie.core.random;

// Only the reflective interface Dice uses; no game code or native random generator is reproduced.
public final class RandLua {
    public static final RandLua INSTANCE = new RandLua();
    public int inits;

    private RandLua() {}

    public void init() {
        inits++;
    }
}
