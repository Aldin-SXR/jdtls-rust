package test1;

public class Caller {
    public void call(Base b) {
        b.run();
        b.helper();
    }

    public void twice(Derived2 d) {
        call(d);
        call(new Derived1());
    }
}
