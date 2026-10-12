package test1.util;

public final class Helper {
    public static final String GREETING = "hello";
    public static int counter;

    private Helper() {
    }

    public static String shout(String text) {
        counter++;
        return text.toUpperCase() + "!";
    }

    public static <T> T first(java.util.List<T> items) {
        return items.get(0);
    }
}
