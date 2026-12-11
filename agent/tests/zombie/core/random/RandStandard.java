package zombie.core.random;

// Only the reflective interface Dice uses; no game code or native random generator is reproduced.
public final class RandStandard {
    public static final RandStandard INSTANCE = new RandStandard();
    public int inits;

    private RandStandard() {}

    public void init() {
        inits++;
    }
}
