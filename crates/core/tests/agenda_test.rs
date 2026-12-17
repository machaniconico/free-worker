use free_worker_core::{
    db::bootstrap_in_memory,
    services::agenda::{today_agenda, TodayAgendaOptions},
};
#[test]
fn boundaries() {
    let c = bootstrap_in_memory(false).unwrap();
    for status in ["done", "skipped", "cancelled", "完了", "対応済み", "取消"] {
        c.execute("INSERT INTO obligations(category,title,status,due_date) VALUES('test','closed',?1,'2026-06-09')",[status]).unwrap();
    }
    for date in ["2026-06-09", "2026-06-10", "2026-06-24", "2026-06-25"] {
        c.execute(
            "INSERT INTO obligations(category,title,due_date) VALUES('test','open',?1)",
            [date],
        )
        .unwrap();
    }
    c.execute_batch("INSERT INTO tasks(title,status,due_date) VALUES('done','done','2026-06-09');
INSERT INTO document_versions(doc_type,title,body,version_label,state,next_review_date) VALUES('other','old','','1','archived','2026-06-09'),('other','public','','2','published','2026-06-09');").unwrap();
    let alerts = |n| {
        today_agenda(
            &c,
            Some("2026-06-10"),
            TodayAgendaOptions {
                soon_days: Some(n),
                stale_days: None,
            },
        )
        .unwrap()
        .alerts
    };
    let a = alerts(14);
    let count = |kind: &str, severity: &str| {
        a.iter()
            .filter(|x| x.kind == kind && x.severity == severity)
            .count()
    };
    assert_eq!(count("obligation", "overdue"), 1);
    assert_eq!(count("obligation", "due_soon"), 2);
    assert_eq!(count("task", "overdue"), 0);
    assert_eq!(count("document_review", "overdue"), 1);
    assert_eq!(count("backup", "overdue"), 1);
    assert_eq!(
        a.iter().find(|x| x.kind == "backup").unwrap().reference["reason"],
        "empty"
    );
    assert_eq!(
        alerts(0)
            .iter()
            .filter(|x| x.kind == "obligation" && x.severity == "due_soon")
            .count(),
        1
    );
    c.execute_batch("INSERT INTO backup_history(file_path,sha256,size_bytes,created_at) VALUES('test','x',1,'2026-06-04')").unwrap();
    assert!(!alerts(14).iter().any(|x| x.kind == "backup"));
    c.execute_batch("UPDATE backup_history SET created_at='2026-06-03'")
        .unwrap();
    assert_eq!(
        alerts(14)
            .iter()
            .find(|x| x.kind == "backup")
            .unwrap()
            .reference["id"],
        1
    );
}

#[test]
fn standalone_task_and_january_remittance() {
    use free_worker_core::router::{dispatch, RouterContext};
    use serde_json::json;
    let mut c = bootstrap_in_memory(true).unwrap();
    let ctx = RouterContext {
        data_dir: Default::default(),
        db_file: Default::default(),
    };
    c.execute(
        "INSERT INTO tasks(id,title,due_date) VALUES(7,'sample','2026-12-31')",
        [],
    )
    .unwrap();
    let task = dispatch(&mut c, &ctx, "GET", "/api/content/tasks/7", None);
    assert_eq!(task.status, 200);
    assert_eq!(task.body["id"], 7);
    assert_eq!(task.body["projectId"], json!(null));
    assert_eq!(
        dispatch(&mut c, &ctx, "GET", "/api/content/tasks/8", None).status,
        404
    );
    for (path, body) in [
        (
            "/api/profile",
            json!({"tradeName":"Synthetic","blueReturnEnabled":true,"payrollEnabled":true}),
        ),
        (
            "/api/payroll-workers",
            json!({"name":"Synthetic","workerType":"blue_family","hiredOn":"2025-01-01","blueFamilyNotificationFiledOn":"2025-02-01","blueFamilyEligibilityConfirmed":true}),
        ),
        (
            "/api/payroll-payments",
            json!({"workerId":1,"fiscalYear":2026,"paidOn":"2026-12-25","payMonth":"2026-12","grossPay":100000,"incomeTaxWithheld":720,"withholdingRemittancePeriod":"monthly"}),
        ),
    ] {
        let r = dispatch(&mut c, &ctx, "POST", path, Some(body));
        assert_eq!(r.status, 201, "{}", r.body);
    }
    let alerts = today_agenda(&c, Some("2027-01-05"), Default::default())
        .unwrap()
        .alerts;
    let a = alerts
        .iter()
        .find(|x| x.kind == "payroll_withholding")
        .unwrap();
    assert!(a.due_date.as_ref().unwrap().starts_with("2027-01"));
    assert_eq!(a.reference["fiscalYear"], 2026);
    assert_eq!(a.reference["paymentIds"], json!([1]));
}
