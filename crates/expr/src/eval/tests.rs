//! Tables here come from the SQL rules, not from this engine's output.

use super::*;
use crate::LikePattern;
use arrow::datatypes::Field;

fn batch(columns: Vec<(&str, ArrayRef)>) -> RecordBatch {
    let fields: Vec<Field> = columns
        .iter()
        .map(|(n, a)| Field::new(*n, a.data_type().clone(), true))
        .collect();
    let arrays = columns.into_iter().map(|(_, a)| a).collect();
    RecordBatch::try_new(Arc::new(Schema::new(fields)), arrays).unwrap()
}

fn bools(values: &[Option<bool>]) -> ArrayRef {
    Arc::new(BooleanArray::from(values.to_vec()))
}

fn dec(values: &[Option<i128>], p: u8, s: i8) -> ArrayRef {
    Arc::new(
        Decimal128Array::from(values.to_vec())
            .with_precision_and_scale(p, s)
            .unwrap(),
    )
}

fn col(b: &RecordBatch, i: usize) -> Expr {
    let schema = b.schema();
    Expr::column(
        i,
        schema.field(i).name(),
        schema.field(i).data_type().clone(),
    )
}

const T: Option<bool> = Some(true);
const F: Option<bool> = Some(false);
const N: Option<bool> = None;

#[test]
fn three_valued_truth_tables() {
    let b = batch(vec![
        ("a", bools(&[T, T, T, F, F, F, N, N, N])),
        ("b", bools(&[T, F, N, T, F, N, T, F, N])),
    ]);
    let run = |op| {
        let e = Expr::binary(op, col(&b, 0), col(&b, 1)).unwrap();
        evaluate(&e, &b)
            .unwrap()
            .as_boolean()
            .iter()
            .collect::<Vec<_>>()
    };
    assert_eq!(run(BinaryOp::And), [T, F, N, F, F, F, N, F, N]);
    assert_eq!(run(BinaryOp::Or), [T, T, T, T, F, N, T, N, N]);
    let not = evaluate(&Expr::Not(Box::new(col(&b, 0))), &b).unwrap();
    assert_eq!(
        not.as_boolean().iter().collect::<Vec<_>>(),
        [F, F, F, T, T, T, N, N, N]
    );
}

#[test]
fn comparison_with_null_is_null_and_where_drops_it() {
    let b = batch(vec![(
        "x",
        Arc::new(Int32Array::from(vec![Some(1), None, Some(3)])),
    )]);
    let e = Expr::binary(BinaryOp::Gt, col(&b, 0), Expr::literal(Value::Int32(1))).unwrap();
    assert_eq!(
        evaluate(&e, &b)
            .unwrap()
            .as_boolean()
            .iter()
            .collect::<Vec<_>>(),
        [F, N, T]
    );
    let keep = evaluate_predicate(&e, &b).unwrap();
    assert_eq!(keep.iter().collect::<Vec<_>>(), [F, F, T]);
    // NOT of null is still null, so the row stays out either way.
    let keep = evaluate_predicate(&Expr::Not(Box::new(e)), &b).unwrap();
    assert_eq!(keep.iter().collect::<Vec<_>>(), [T, F, F]);
}

#[test]
fn in_list_with_null_never_returns_false() {
    let b = batch(vec![(
        "x",
        Arc::new(Int32Array::from(vec![Some(1), Some(2), None])),
    )]);
    let list = |negated| Expr::InList {
        expr: Box::new(col(&b, 0)),
        list: vec![
            Expr::literal(Value::Int32(1)),
            Expr::Literal {
                value: Value::Null,
                ty: DataType::Int32,
            },
        ],
        negated,
    };
    let run = |e| {
        evaluate(&e, &b)
            .unwrap()
            .as_boolean()
            .iter()
            .collect::<Vec<_>>()
    };
    assert_eq!(run(list(false)), [T, N, N]);
    assert_eq!(run(list(true)), [F, N, N]);
}

#[test]
fn like_keeps_nulls() {
    let b = batch(vec![(
        "s",
        Arc::new(StringArray::from(vec![Some("promo x"), Some("y"), None])),
    )]);
    let like = |negated| Expr::Like {
        expr: Box::new(col(&b, 0)),
        pattern: LikePattern::new("promo%"),
        negated,
    };
    let run = |e| {
        evaluate(&e, &b)
            .unwrap()
            .as_boolean()
            .iter()
            .collect::<Vec<_>>()
    };
    assert_eq!(run(like(false)), [T, F, N]);
    assert_eq!(run(like(true)), [F, T, N]);
}

#[test]
fn decimal_multiply_adds_scales_and_stays_exact() {
    // 12345.67 * (1 - 0.07) * (1 + 0.08) = 12399.990948 (worked by hand)
    let b = batch(vec![
        ("price", dec(&[Some(1_234_567), None], 15, 2)),
        ("disc", dec(&[Some(7), Some(1)], 15, 2)),
        ("tax", dec(&[Some(8), Some(1)], 15, 2)),
    ]);
    let one = || Expr::literal(Value::Int32(1));
    let disc = Expr::binary(BinaryOp::Sub, one(), col(&b, 1)).unwrap();
    let tax = Expr::binary(BinaryOp::Add, one(), col(&b, 2)).unwrap();
    let net = Expr::binary(BinaryOp::Mul, col(&b, 0), disc).unwrap();
    assert_eq!(net.data_type(), DataType::Decimal128(31, 4));
    let charge = Expr::binary(BinaryOp::Mul, net, tax).unwrap();
    let out = evaluate(&charge, &b).unwrap();
    let out = out.as_primitive::<arrow::datatypes::Decimal128Type>();
    assert_eq!(out.scale(), 6);
    assert_eq!(out.value(0), 12_399_990_948);
    assert!(out.is_null(1));
}

#[test]
fn decimal_add_uses_larger_scale() {
    let b = batch(vec![
        ("a", dec(&[Some(150)], 5, 2)),
        ("b", dec(&[Some(1)], 5, 3)),
    ]);
    let sum = Expr::binary(BinaryOp::Add, col(&b, 0), col(&b, 1)).unwrap();
    assert_eq!(sum.data_type(), DataType::Decimal128(7, 3));
    let out = evaluate(&sum, &b).unwrap();
    assert_eq!(
        out.as_primitive::<arrow::datatypes::Decimal128Type>()
            .value(0),
        1501
    );
}

#[test]
fn overflow_is_an_error_never_a_wrap() {
    let big = 99_999_999_999_999_999_999_999_999_999_999_999_999_i128;
    let b = batch(vec![
        ("d", dec(&[Some(big)], 38, 0)),
        ("i", Arc::new(Int32Array::from(vec![i32::MAX]))),
        ("l", Arc::new(Int64Array::from(vec![i64::MAX]))),
    ]);
    for (i, op) in [
        (0, BinaryOp::Add),
        (0, BinaryOp::Mul),
        (1, BinaryOp::Add),
        (2, BinaryOp::Mul),
    ] {
        let e = Expr::binary(op, col(&b, i), col(&b, i)).unwrap();
        assert!(evaluate(&e, &b).is_err(), "column {i} {op:?}");
    }
}

#[test]
fn literals_fold_and_decimal_literals_compare_exactly() {
    let six = Expr::literal(Value::Decimal(6, 3, 2));
    let one = Expr::literal(Value::Decimal(1, 3, 2));
    let e = Expr::binary(BinaryOp::Sub, six, one).unwrap();
    assert!(
        matches!(
            e,
            Expr::Literal {
                value: Value::Decimal(5, _, 2),
                ..
            }
        ),
        "{e:?}"
    );
    let b = batch(vec![("d", dec(&[Some(5), Some(6)], 15, 2))]);
    let e = Expr::binary(BinaryOp::GtEq, e, col(&b, 0)).unwrap();
    assert_eq!(
        evaluate(&e, &b)
            .unwrap()
            .as_boolean()
            .iter()
            .collect::<Vec<_>>(),
        [T, F]
    );
}

#[test]
fn division_is_floating_point() {
    let b = batch(vec![("x", Arc::new(Int32Array::from(vec![7, -1, 0])))]);
    let half = Expr::binary(BinaryOp::Div, col(&b, 0), Expr::literal(Value::Int32(2))).unwrap();
    let out = evaluate(&half, &b).unwrap();
    assert_eq!(
        out.as_primitive::<Float64Type>().values().as_ref(),
        [3.5, -0.5, 0.0]
    );
    let zero = Expr::binary(BinaryOp::Div, col(&b, 0), Expr::literal(Value::Int32(0))).unwrap();
    let out = evaluate(&zero, &b).unwrap();
    let v = out.as_primitive::<Float64Type>().values().to_vec();
    assert_eq!(v[..2], [f64::INFINITY, f64::NEG_INFINITY]);
    assert!(v[2].is_nan());
}

#[test]
fn case_runs_each_branch_only_where_needed() {
    // MAX + 1 overflows, but only on the row the guard keeps out.
    let b = batch(vec![(
        "x",
        Arc::new(Int32Array::from(vec![Some(1), Some(i32::MAX), None])),
    )]);
    let small = Expr::binary(BinaryOp::Lt, col(&b, 0), Expr::literal(Value::Int32(10))).unwrap();
    let plus = Expr::binary(BinaryOp::Add, col(&b, 0), Expr::literal(Value::Int32(1))).unwrap();
    let e = Expr::Case {
        branches: vec![(small, plus)],
        otherwise: Box::new(Expr::literal(Value::Int32(-1))),
        ty: DataType::Int32,
    };
    let out = evaluate(&e, &b).unwrap();
    // A null condition is not true, so the null row takes ELSE.
    assert_eq!(
        out.as_primitive::<arrow::datatypes::Int32Type>()
            .values()
            .as_ref(),
        [2, -1, -1]
    );
}

#[test]
fn intervals_clamp_to_month_end() {
    let date = |s: &str| Date32Type::from_naive_date(s.parse().unwrap());
    let cases = [
        ("1998-12-01", 0, -90, "1998-09-02"),
        ("1995-01-31", 1, 0, "1995-02-28"),
        ("1996-01-31", 1, 0, "1996-02-29"),
        ("1994-01-01", 12, 0, "1995-01-01"),
        ("1994-03-31", -1, 0, "1994-02-28"),
    ];
    for (from, months, days, to) in cases {
        assert_eq!(
            shift_date(date(from), months, days),
            Some(date(to)),
            "{from}"
        );
    }
}

#[test]
fn negative_zero_equals_zero() {
    let b = batch(vec![(
        "x",
        Arc::new(Float64Array::from(vec![-0.0, 0.0, f64::NAN])),
    )]);
    let zero = Expr::literal(Value::Float64(0.0));
    let e = Expr::binary(BinaryOp::Eq, col(&b, 0), zero.clone()).unwrap();
    assert_eq!(
        evaluate(&e, &b)
            .unwrap()
            .as_boolean()
            .iter()
            .collect::<Vec<_>>(),
        [T, T, F]
    );
    // NaN sorts above every other number, as in DuckDB.
    let e = Expr::binary(BinaryOp::Gt, col(&b, 0), zero).unwrap();
    assert_eq!(
        evaluate(&e, &b)
            .unwrap()
            .as_boolean()
            .iter()
            .collect::<Vec<_>>(),
        [F, F, T]
    );
}

#[test]
fn every_nan_is_the_same_and_sorts_last() {
    let b = batch(vec![(
        "x",
        Arc::new(Float64Array::from(vec![f64::NAN, -f64::NAN, f64::INFINITY])),
    )]);
    let one = Expr::literal(Value::Float64(1.0));
    let e = Expr::binary(BinaryOp::Gt, col(&b, 0), one).unwrap();
    assert_eq!(
        evaluate(&e, &b)
            .unwrap()
            .as_boolean()
            .iter()
            .collect::<Vec<_>>(),
        [T, T, T]
    );
    let nan = Expr::literal(Value::Float64(-f64::NAN));
    let e = Expr::binary(BinaryOp::Eq, col(&b, 0), nan).unwrap();
    assert_eq!(
        evaluate(&e, &b)
            .unwrap()
            .as_boolean()
            .iter()
            .collect::<Vec<_>>(),
        [T, T, F]
    );
}
