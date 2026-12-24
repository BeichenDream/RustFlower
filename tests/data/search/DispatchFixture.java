package dispatch;

interface Contract {
    String label();
}

interface Narrow extends Contract {}

class Base implements Narrow {
    public String label() { return "base"; }
}

class Inherited extends Base {}

class Override extends Inherited {
    public String label() { return super.label(); }
}

interface Unrelated {
    String label();
}

class Other implements Unrelated {
    public String label() { return "other"; }
}

interface EmptyContract {
    String pending();
}

interface EmptyNarrow extends EmptyContract {}

interface DefaultContract {
    default String label() { return "default"; }
}

class InheritedDefault implements DefaultContract {}

class Calls {
    static String viaContract(Contract receiver) { return receiver.label(); }
    static String viaNarrow(Narrow receiver) { return receiver.label(); }
    static String viaBase(Base receiver) { return receiver.label(); }
    static String viaInherited(Inherited receiver) { return receiver.label(); }
    static String viaOverride(Override receiver) { return receiver.label(); }
    static String viaUnrelated(Unrelated receiver) { return receiver.label(); }
    static String viaEmpty(EmptyNarrow receiver) { return receiver.pending(); }
    static String viaDefault(DefaultContract receiver) { return receiver.label(); }
    static String viaInheritedDefault(InheritedDefault receiver) { return receiver.label(); }
    static String entry(Narrow receiver) { return viaNarrow(receiver); }
}
