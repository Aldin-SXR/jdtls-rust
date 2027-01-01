package a;
import lib.*;
public class A {
    Box rawBox;
    Box<String> strBox;
    Box<Integer> intBox;
    Box<Object> objBox;
    Shape<String> shape;
    Box.Node<String> node;
    Kind kind = Kind.ONE;
    StringBox sbox = new StringBox();
    @Mark("a") String s;
    void m() { strBox.get(); shape.get( ); strBox.put("a"); shape.put( "b"); strBox.area(1); shape.area(2 ); rawBox.value = 1; sbox.label = ""; strBox.visit(node); shape.visit( node); node.link(null); kind.next(); strBox.self(); strBox.conv(null); new Box<String>("v"); new Box<String>(); new Box.Node<String>("n"); StringBox.pick(kind); sbox.toString(); }
}
