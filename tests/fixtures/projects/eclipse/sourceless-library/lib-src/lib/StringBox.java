package lib;
@Mark("x") public class StringBox extends Box<String> {
  @Mark("f") public String label;
  Kind kind = Kind.ONE;
  @Mark("m") @Override public String get() { return label; }
  @Override public void put(String v) { label = v; super.put(v); }
  public void area(int a, String... names) { super.area(a, names); }
  void use(Box<String> b, Shape<String> s) { b.get(); s.put("a"); area(1); }
  public static Kind pick(Kind k) { switch (k) { case ONE: return Kind.TWO; default: return k; } }
}
