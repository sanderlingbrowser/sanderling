(() => {
  const rows = [];
  const operators = ["+=", "-=", "*=", "/=", "%=", "**=", "<<=", ">>=", ">>>=", "&=", "^=", "|="];
  const layouts = ["register", "captured"];
  function encode(x) {
    if (typeof x === "number") {
      if (Object.is(x, -0)) return "number:-0";
      return "number:" + String(x);
    }
    if (x === null) return "null";
    if (typeof x === "object") return "object:" + x.label;
    return typeof x + ":" + String(x);
  }
  function env() {
    return {
      boom: {}, events: [], index: 0, rows: [0],
      invoke(value) { this.events.push("call"); return value; },
      finish(x, expression, caught) {
        const error = caught === undefined ? "ok" : caught === this.boom ? "sentinel" : caught.name;
        return [error, encode(x), encode(expression), this.events.join(",")];
      }
    };
  }
  function make(op, layout, rhs) {
    const capture = layout === "captured" ? "box.change = value => { x = value; };" : "";
    return Function("box", "start",
      "let x = start, result, failure;" + capture +
      "try { result = (x " + op + " " + rhs + "); } catch (error) { failure = error; }" +
      "return box.finish(x, result, failure);");
  }
  const values = [
    ["plain", 11, 2], ["string", "9", 2], ["boolean", true, false],
    ["null", null, 3], ["undefined", undefined, 2], ["negative-zero", -0, 3],
    ["overflow", 1e308, 4], ["infinity", Infinity, -2], ["not-a-number", NaN, 7],
    ["bigints", 11n, 2n], ["mixed-bigint", 11n, 2], ["symbol", Symbol("left"), 2]
  ];
  for (const op of operators) {
    for (const layout of layouts) {
      const run = make(op, layout, "box.invoke(box.rows[box.index])");
      const one = (name, left, right) => {
        const b = env(); b.rows[0] = right;
        return run(b, left);
      };
      for (const [name, left, right] of values) rows.push(["cold/"+layout+"/"+op+"/"+name, one(name,left,right)]);
      for (let i = 0; i < 650; ++i) one("", i & 15, 2);
      for (const [name, left, right] of values) rows.push(["warm/"+layout+"/"+op+"/"+name, one(name,left,right)]);
    }
  }
  for (const op of ["&&=", "||=", "??="]) {
    for (const layout of layouts) {
      const run = make(op, layout, "box.invoke(box.rows[box.index])");
      for (const [name, value] of [["zero",0], ["truth",1], ["nil",null], ["undefined",undefined], ["empty",""]]) {
        const b=env(); b.rows[0]=7;
        rows.push(["short-circuit/"+layout+"/"+op+"/"+name, run(b,value)]);
      }
    }
  }
  const rhsCases = [
    ["zero-arguments", "box.invoke()"],
    ["static-property", "box.invoke(box.items.value)"],
    ["computed-key", "box.invoke(box.items[box.key])"],
    ["computed-callee", "box.methods[box.select()](4)"],
    ["conditional", "box.invoke(box.index ? 'unused' : box.items.value)"],
    ["assignment-in-arg", "box.invoke(x = 13)"],
    ["assignment-in-key", "box.invoke(box.rows[(x = 13, 0)])"],
    ["spread-iterator", "box.invoke(...box.spread)"],
    ["direct-eval", "eval('x=21; 5')"],
    ["throwing-callee", "box.fail()"],
    ["throwing-arg", "box.invoke(box.fail())"],
    ["throwing-getter", "box.invoke(box.items.bad)"]
  ];
  for (const layout of layouts) for (const [name,rhs] of rhsCases) {
    const run = make("+=",layout,rhs);
    const b=env();
    b.items = {
      get value() { b.events.push("get"); if (b.change) b.change(39); return 3; },
      get bad() { b.events.push("get-bad"); if (b.change) b.change(43); throw b.boom; }
    };
    b.key = { [Symbol.toPrimitive](hint) { b.events.push("key:"+hint); if (b.change) b.change(37); return "value"; } };
    b.methods = { chosen(n) { b.events.push(this===b.methods ? "method:this" : "method:wrong"); return n; } };
    b.select = () => { b.events.push("select"); if (b.change) b.change(41); return "chosen"; };
    b.fail = () => { b.events.push("throw"); if (b.change) b.change(47); throw b.boom; };
    b.spread = { *[Symbol.iterator]() { b.events.push("iterator"); if (b.change) b.change(53); yield 6; } };
    rows.push(["rhs/"+layout+"/"+name,run(b,8)]);
  }
  for (const layout of layouts) for (const op of ["+=","*=","<<="]) {
    for (const stage of ["normal","lhs-throws","rhs-throws","call-throws"]) {
      const run=make(op,layout,"box.invoke(box.rows[box.index])");
      const b=env();
      const object=(side,value) => ({label:side,[Symbol.toPrimitive](hint) {
        b.events.push(side+":"+hint); if (b.change) b.change(side==="lhs"?61:67);
        if (stage===side+"-throws") throw b.boom;
        return value;
      }});
      b.rows[0]=object("rhs",3);
      b.invoke=function(value) { this.events.push("call"); if (this.change) this.change(59); if(stage==="call-throws") throw this.boom; return value; };
      rows.push(["coercion/"+layout+"/"+op+"/"+stage,run(b,object("lhs",5))]);
    }
  }
  for (const strict of [false,true]) for (const op of ["+=","*=","^="]) {
    const apply=Function("value","box",(strict?'"use strict";':"")+
      "const mapped=arguments;box.invoke=function(){mapped[0]=40;box.events.push('arg='+mapped[0]);return 3;};"+
      "const result=(value "+op+" box.invoke());return [box.finish(value,result),encodeArg(mapped[0])];"+
      "function encodeArg(x){return typeof x+':'+String(x);}");
    const b=env();
    rows.push(["parameters/"+(strict?"strict":"sloppy")+"/"+op,apply(5,b)]);
  }
  function assignmentResult(op) {
    const b=env();
    const a=new Uint8Array([255,3]);
    b.rows=a;
    return make(op,"register","box.invoke(box.rows[box.index+1])")(b,a[0]);
  }
  for (const op of operators) rows.push(["typed-array-rhs/"+op,assignmentResult(op)]);
  return rows;
})()
