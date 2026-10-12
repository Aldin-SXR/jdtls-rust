package test1;

public class Square implements Shape {
    private final double side;

    public Square(double side) {
        this.side = side;
    }

    @Override
    public double area() {
        return side * side;
    }

    public static class Builder {
        private double side;

        public Builder side(double s) {
            this.side = s;
            return this;
        }

        public Square build() {
            return new Square(side);
        }
    }
}
