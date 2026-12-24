package overloads;

public class OverloadedMethod {
    public int score(String text, String suffix) {
        return text.length() + suffix.length();
    }

    public int score(String text, String suffix, long weight) {
        return (int) (score(text, suffix) + weight);
    }

    public int scoreOther() {
        return 42;
    }
}
