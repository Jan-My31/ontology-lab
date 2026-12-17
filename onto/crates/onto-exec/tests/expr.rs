use onto_core::{DataType, FunctionDef, Property};
use onto_exec::expr::{EvalContext, check_syntax, days_between, parse, truthy};
use serde_json::{Map, Value, json};

fn ctx_parts() -> (Map<String, Value>, Map<String, Value>) {
    let record = json!({
        "status": "open",
        "promised_date": "2026-12-20",
        "quantity": 10,
        "valid_to": null
    });
    let params = json!({"new_date": "2027-01-10", "reason": "客户调整"});
    (
        record.as_object().unwrap().clone(),
        params.as_object().unwrap().clone(),
    )
}

fn eval(src: &str) -> Result<Value, String> {
    let (record, params) = ctx_parts();
    let ctx = EvalContext {
        record: &record,
        params: &params,
        today: "2026-12-17",
        functions: &[],
    };
    parse(src)
        .map_err(|e| e.to_string())?
        .eval(&ctx)
        .map_err(|e| e.to_string())
}

fn eval_error(src: &str) -> String {
    eval(src).unwrap_err()
}

#[test]
fn comparisons_and_logic() {
    assert_eq!(eval("record.status == \"open\"").unwrap(), json!(true));
    assert_eq!(eval("record.status != \"open\"").unwrap(), json!(false));
    assert_eq!(
        eval("record.quantity >= 10 && record.status == \"open\"").unwrap(),
        json!(true)
    );
    assert_eq!(eval("!(record.quantity > 10)").unwrap(), json!(true));
    assert_eq!(
        eval("record.status == \"closed\" || params.reason == \"客户调整\"").unwrap(),
        json!(true)
    );
    assert_eq!(eval("params.missing == null").unwrap(), json!(true));
    assert_eq!(eval("record.valid_to == null").unwrap(), json!(true));
}

#[test]
fn dates_and_arithmetic() {
    assert_eq!(eval("today").unwrap(), json!("2026-12-17"));
    assert_eq!(eval("today()").unwrap(), json!("2026-12-17"));
    assert_eq!(
        eval("daysBetween(today(), record.promised_date)").unwrap(),
        json!(3)
    );
    assert_eq!(
        eval("daysBetween(record.promised_date, params.new_date) > 14").unwrap(),
        json!(true)
    );
    assert_eq!(
        eval("daysBetween(params.new_date, record.promised_date)").unwrap(),
        json!(-21)
    );
    assert_eq!(eval("1 + 2 * 3").unwrap(), json!(7));
    assert_eq!(eval("(1 + 2) * 3").unwrap(), json!(9));
    assert_eq!(eval("10 / 4").unwrap(), json!(2.5));
    assert_eq!(eval("10 / 2").unwrap(), json!(5));
    assert_eq!(eval("record.quantity - 3").unwrap(), json!(7));
    assert_eq!(eval("-record.quantity").unwrap(), json!(-10));
    assert_eq!(
        eval("\"A\" + \"-\" + params.reason").unwrap(),
        json!("A-客户调整")
    );
}

#[test]
fn coalesce_and_len() {
    assert_eq!(
        eval("coalesce(null, \"\", record.promised_date)").unwrap(),
        json!("2026-12-20")
    );
    assert_eq!(eval("len(params.reason)").unwrap(), json!(4));
    assert_eq!(eval("coalesce(params.missing, null)").unwrap(), Value::Null);
}

#[test]
fn truthiness_rules() {
    assert!(!truthy(&Value::Null));
    assert!(!truthy(&json!(false)));
    assert!(!truthy(&json!(0)));
    assert!(!truthy(&json!("")));
    assert!(!truthy(&json!([])));
    assert!(!truthy(&json!({})));
    assert!(truthy(&json!("0")));
    assert!(truthy(&json!(1)));
    assert!(truthy(&json!([0])));
}

#[test]
fn syntax_errors_have_positions() {
    for bad in ["", "record.", "1 +", "(1 + 2", "1 2", "record..x", "\"abc"] {
        let err = parse(bad).unwrap_err();
        assert!(!err.message.is_empty(), "bad: {bad:?}");
        assert!(check_syntax(bad).is_err(), "bad: {bad:?}");
    }
    assert!(check_syntax("record.status == \"open\"").is_ok());
}

#[test]
fn runtime_errors() {
    assert!(eval_error("missing == 1").contains("未知标识符"));
    assert!(eval_error("unknownFn(1)").contains("未知函数"));
    assert!(eval_error("record.status > 1").contains("不能比较大小"));
    assert!(eval_error("1 / 0").contains("除数为 0"));
    assert!(eval_error("daysBetween(\"not-a-date\", today)").contains("不是日期"));
    assert!(eval_error("len(1)").contains("len 不支持"));
}

#[test]
fn duration_between_dates() {
    assert_eq!(days_between("2026-12-17", "2026-12-20").unwrap(), 3);
    assert_eq!(days_between("2026-12-17", "2027-01-01").unwrap(), 15);
    assert_eq!(days_between("2024-02-28", "2024-03-01").unwrap(), 2);
    assert_eq!(days_between("2026-12-17", "2026-12-17").unwrap(), 0);
    assert!(days_between("2026-13-01", "2026-12-17").is_err());
}

fn eval_fn(src: &str, functions: &[FunctionDef]) -> Result<Value, String> {
    let (record, params) = ctx_parts();
    let ctx = EvalContext {
        record: &record,
        params: &params,
        today: "2026-12-17",
        functions,
    };
    parse(src)
        .map_err(|e| e.to_string())?
        .eval(&ctx)
        .map_err(|e| e.to_string())
}

fn func(id: &str, name: &str, params: &[(&str, DataType)], expression: &str) -> FunctionDef {
    FunctionDef {
        id: id.into(),
        name: name.into(),
        params: params
            .iter()
            .map(|(n, t)| Property {
                name: (*n).into(),
                data_type: *t,
                ..Default::default()
            })
            .collect(),
        expression: expression.into(),
        ..Default::default()
    }
}

#[test]
fn custom_functions_are_called_and_nested() {
    let funcs = vec![
        func(
            "fn_is_long",
            "isLong",
            &[("from", DataType::Date), ("to", DataType::Date)],
            "daysBetween(params.from, params.to) > 14",
        ),
        func(
            "fn_extra",
            "extraDays",
            &[("from", DataType::Date), ("to", DataType::Date)],
            "daysBetween(params.from, params.to) - 14",
        ),
        func(
            "fn_is_extra",
            "isExtra",
            &[("from", DataType::Date), ("to", DataType::Date)],
            "extraDays(params.from, params.to) > 0",
        ),
        func(
            "fn_label",
            "label",
            &[("to", DataType::Date)],
            "\"改期至 \" + params.to",
        ),
    ];
    assert_eq!(
        eval_fn("isLong(record.promised_date, params.new_date)", &funcs).unwrap(),
        json!(true)
    );
    assert_eq!(
        eval_fn("isLong(params.new_date, record.promised_date)", &funcs).unwrap(),
        json!(false)
    );
    assert_eq!(
        eval_fn("extraDays(record.promised_date, params.new_date)", &funcs).unwrap(),
        json!(7)
    );
    assert_eq!(
        eval_fn("isExtra(record.promised_date, params.new_date)", &funcs).unwrap(),
        json!(true)
    );
    assert_eq!(
        eval_fn("label(params.new_date)", &funcs).unwrap(),
        json!("改期至 2027-01-10")
    );
    // 实参可以是表达式：today() 到 2027-01-10 为 24 天
    assert_eq!(
        eval_fn("isLong(today(), params.new_date)", &funcs).unwrap(),
        json!(true)
    );
    // 函数只绑定自己的参数，看不到调用方 record
    let peek = func("fn_peek", "peek", &[], "record.status == \"open\"");
    assert_eq!(eval_fn("peek()", &[peek]).unwrap(), json!(false));
}

#[test]
fn function_errors_and_ast_helpers() {
    let funcs = vec![func(
        "fn_is_long",
        "isLong",
        &[("from", DataType::Date), ("to", DataType::Date)],
        "daysBetween(params.from, params.to) > 14",
    )];
    assert!(
        eval_fn("isLong(record.promised_date)", &funcs)
            .unwrap_err()
            .contains("需要 2 个参数")
    );
    assert!(
        eval_fn("unknownFn(1)", &funcs)
            .unwrap_err()
            .contains("未知函数")
    );
    // 运行时递归兜底
    let loopy = func(
        "fn_loop",
        "loopFn",
        &[("x", DataType::Integer)],
        "loopFn(params.x)",
    );
    let err = eval_fn("loopFn(1)", &[loopy]).unwrap_err();
    assert!(err.contains("疑似递归"), "{err}");

    // 静态解析：顶层标识符与函数调用
    let parsed = parse("isLong(record.promised_date, params.new_date) && today() != \"\"").unwrap();
    assert_eq!(
        parsed.root_identifiers(),
        vec!["params".to_string(), "record".to_string()]
    );
    assert_eq!(
        parsed.calls(),
        vec![("isLong".to_string(), 2), ("today".to_string(), 0)]
    );
}
