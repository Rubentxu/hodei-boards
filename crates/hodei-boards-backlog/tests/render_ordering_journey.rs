//! HDB-177: caracterizacion previa de la ordenacion en `render`.
//!
//! Este journey fija, a traves de la API publica, el recorrido de
//! paginacion y el desempate identicos antes de separar la ordenacion
//! de la presentacion de grafos en modulos privados. Debe repetirse
//! identico tras el refactor: orden por defecto (ordinal, prioridad e
//! identificador), ordenes con nombre, paginacion JSON guiada por
//! `total`/`nextSkip`, agrupacion plana por estado y orden de nodos y
//! aristas del grafo de dependencias.

use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::render::api_dependency_graph_json;
use hodei_boards_backlog::task::Task;
use hodei_boards_backlog::{
    render_task_list_json, render_task_list_plain, render_task_view_plain, sort_for_list,
};

fn config() -> BacklogConfig {
    let mut config = BacklogConfig::default();
    config.statuses = vec![
        "To Do".to_string(),
        "In Progress".to_string(),
        "Done".to_string(),
    ];
    config.task_prefix = Some("task".to_string());
    config
}

fn task(id: &str, title: &str, status: &str, priority: Option<&str>, ordinal: Option<i64>) -> Task {
    Task {
        id: id.to_string(),
        title: title.to_string(),
        status: status.to_string(),
        priority: priority.map(str::to_string),
        ordinal,
        ..Task::default()
    }
}

/// Corpus con empates deliberados, presentado en orden revuelto a proposito.
fn tied_corpus() -> Vec<Task> {
    vec![
        task("TASK-6", "sixth", "In Progress", None, None),
        task(
            "TASK-10",
            "tenth",
            "In Progress",
            Some("medium"),
            Some(1000),
        ),
        task("TASK-4", "fourth", "Done", Some("high"), None),
        task("TASK-2", "second", "To Do", Some("medium"), Some(1000)),
        task("TASK-5", "fifth", "To Do", Some("high"), None),
        task("TASK-1", "first", "Done", Some("low"), Some(500)),
        task("TASK-3", "third", "To Do", Some("high"), Some(1000)),
    ]
}

fn ids(tasks: &[Task]) -> Vec<String> {
    tasks.iter().map(|task| task.id.clone()).collect()
}

#[test]
fn desempate_por_defecto_ordinal_prioridad_e_identificador() {
    let config = config();
    let sorted = sort_for_list(&tied_corpus(), None, &config);
    // Ordinal menor primero pese a prioridad baja; a igual ordinal manda la
    // prioridad (alta antes que media) y a igual prioridad el identificador
    // numerico (TASK-2 antes que TASK-10). Sin ordinal van al final.
    assert_eq!(
        ids(&sorted),
        vec!["TASK-1", "TASK-3", "TASK-2", "TASK-10", "TASK-4", "TASK-5", "TASK-6"]
    );
}

#[test]
fn ordenes_con_nombre_respetan_su_desempate() {
    let config = config();
    let corpus = tied_corpus();
    assert_eq!(
        ids(&sort_for_list(&corpus, Some("id"), &config)),
        vec!["TASK-1", "TASK-2", "TASK-3", "TASK-4", "TASK-5", "TASK-6", "TASK-10"]
    );
    assert_eq!(
        ids(&sort_for_list(&corpus, Some("priority"), &config)),
        vec!["TASK-3", "TASK-4", "TASK-5", "TASK-2", "TASK-10", "TASK-1", "TASK-6"]
    );
    let expected_ordinal = vec![
        "TASK-1", "TASK-2", "TASK-3", "TASK-10", "TASK-4", "TASK-5", "TASK-6",
    ];
    assert_eq!(
        ids(&sort_for_list(&corpus, Some("ordinal"), &config)),
        expected_ordinal
    );
    // El nombre del campo se normaliza a minusculas.
    assert_eq!(
        ids(&sort_for_list(&corpus, Some("ORDINAL"), &config)),
        expected_ordinal
    );
    // Un campo desconocido cae en el orden por defecto.
    assert_eq!(
        ids(&sort_for_list(&corpus, Some("created_at"), &config)),
        ids(&sort_for_list(&corpus, None, &config))
    );
}

/// Replica la seleccion por ventanas de la CLI sobre la lista ya ordenada:
/// `end` recorta por tamano de pagina, `cut` exige ventana menor que el
/// total y `nextSkip` vale `end` solo mientras queden elementos.
fn page_window<'a>(
    sorted: &'a [Task],
    skip: usize,
    page_size: usize,
) -> (&'a [Task], Option<(usize, Option<usize>)>) {
    let total = sorted.len();
    let end = total.min(skip.saturating_add(page_size));
    let windowed = &sorted[skip..end];
    let cut = windowed.len() < total;
    let next_skip = if end < total { Some(end) } else { None };
    let page = if cut { Some((total, next_skip)) } else { None };
    (windowed, page)
}

#[test]
fn recorrido_de_paginacion_json_sin_huecos_ni_repetidos() {
    let config = config();
    let corpus = tied_corpus();
    let sorted = sort_for_list(&corpus, None, &config);
    let mut visited: Vec<String> = Vec::new();
    let mut skip = 0usize;
    loop {
        let (windowed, page) = page_window(&sorted, skip, 2);
        let rendered = render_task_list_json(windowed, &corpus, &config, page);
        let document: serde_json::Value = serde_json::from_str(&rendered).expect("json valido");
        assert_eq!(document["schemaVersion"], 1);
        assert_eq!(document["kind"], "task-list");
        assert_eq!(document["total"], 7, "total en la pagina de skip {skip}");
        let page_ids: Vec<String> = document["tasks"]
            .as_array()
            .expect("tasks")
            .iter()
            .map(|task| task["id"].as_str().expect("id").to_string())
            .collect();
        assert_eq!(
            page_ids,
            ids(windowed),
            "la ventana renderizada conserva el orden en skip {skip}"
        );
        visited.extend(page_ids);
        match document["nextSkip"].clone() {
            serde_json::Value::Null => break,
            serde_json::Value::Number(next) => {
                skip = next.as_u64().expect("nextSkip numerico") as usize
            }
            other => panic!("nextSkip inesperado en skip {skip}: {other}"),
        }
    }
    // El recorrido completo reproduce el orden total sin huecos ni repetidos.
    assert_eq!(visited, ids(&sorted));
    let mut seen = std::collections::HashSet::new();
    for id in &visited {
        assert!(seen.insert(id.clone()), "identificador repetido: {id}");
    }
    // Una pagina que cubre todo el corpus no publica total ni nextSkip.
    let (windowed, page) = page_window(&sorted, 0, 100);
    assert_eq!(page, None);
    let rendered = render_task_list_json(windowed, &corpus, &config, page);
    let document: serde_json::Value = serde_json::from_str(&rendered).expect("json valido");
    assert!(
        document.get("total").is_none(),
        "sin total cuando no hay corte"
    );
    assert!(
        document.get("nextSkip").is_none(),
        "sin nextSkip cuando no hay corte"
    );
    assert_eq!(document["tasks"].as_array().expect("tasks").len(), 7);
}

#[test]
fn lista_plana_agrupa_por_estado_y_conserva_el_orden() {
    let config = config();
    let sorted = sort_for_list(&tied_corpus(), None, &config);
    let rendered = render_task_list_plain(&sorted, None, &config);
    assert_eq!(
        rendered,
        "To Do:\n  [HIGH] TASK-3 - third\n  [MEDIUM] TASK-2 - second\n  [HIGH] TASK-5 - fifth\n\nIn Progress:\n  [MEDIUM] TASK-10 - tenth\n  TASK-6 - sixth\n\nDone:\n  [LOW] TASK-1 - first\n  [HIGH] TASK-4 - fourth\n\n"
    );
    // Con orden por prioridad la lista plana no secciona por estado.
    let by_priority = sort_for_list(&tied_corpus(), Some("priority"), &config);
    let rendered = render_task_list_plain(&by_priority, Some("priority"), &config);
    assert!(rendered.starts_with("Tasks (sorted by priority):\n  [HIGH] TASK-3 - third (To Do)\n"));
}

fn graph_corpus() -> Vec<Task> {
    let mut root = task("TASK-2", "root", "To Do", None, None);
    root.dependencies = vec![
        "TASK-10".to_string(),
        "TASK-1".to_string(),
        "TASK-99".to_string(),
    ];
    let mut middle = task("TASK-1", "middle", "To Do", None, None);
    middle.dependencies = vec!["TASK-3".to_string()];
    vec![
        root,
        middle,
        task("TASK-3", "leaf", "Done", None, None),
        task("TASK-10", "ten", "To Do", None, None),
    ]
}

#[test]
fn grafo_ordena_raiz_primero_y_resto_por_identificador() {
    let config = config();
    let corpus = graph_corpus();
    let document = api_dependency_graph_json(&corpus[0], &corpus, &config);
    assert_eq!(document["rootId"], "TASK-2");
    let node_ids: Vec<&str> = document["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .map(|node| node["id"].as_str().expect("id de nodo"))
        .collect();
    assert_eq!(
        node_ids,
        vec!["TASK-2", "TASK-1", "TASK-3", "TASK-10", "TASK-99"]
    );
    let edges: Vec<(&str, &str)> = document["edges"]
        .as_array()
        .expect("edges")
        .iter()
        .map(|edge| {
            (
                edge["from"].as_str().expect("from"),
                edge["to"].as_str().expect("to"),
            )
        })
        .collect();
    assert_eq!(
        edges,
        vec![
            ("TASK-1", "TASK-3"),
            ("TASK-2", "TASK-1"),
            ("TASK-2", "TASK-10"),
            ("TASK-2", "TASK-99"),
        ]
    );
    let node = |id: &str| {
        document["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .find(|node| node["id"] == id)
            .expect("nodo presente")
            .clone()
    };
    assert_eq!(node("TASK-1")["dependencyDepth"], 1);
    assert_eq!(node("TASK-3")["dependencyDepth"], 2);
    assert_eq!(node("TASK-3")["completed"], true);
    assert_eq!(node("TASK-99")["state"], "missing");
    assert_eq!(node("TASK-99")["title"], serde_json::Value::Null);
}

#[test]
fn grafo_plano_lista_dependencias_directas_en_orden() {
    let config = config();
    let corpus = graph_corpus();
    let rendered = render_task_view_plain(
        &corpus[0],
        &corpus,
        &config,
        std::path::Path::new("."),
        false,
    );
    assert!(
        rendered.contains("Depends on (3 direct, 4 total):"),
        "cabecera del grafo:\n{rendered}"
    );
    let position = |needle: &str| {
        rendered
            .find(needle)
            .unwrap_or_else(|| panic!("falta {needle}"))
    };
    let first = position("TASK-1 - middle");
    let second = position("TASK-10 - ten");
    let third = position("TASK-99 - unknown task ID");
    assert!(
        first < second && second < third,
        "hijos directos en orden de identificador:\n{rendered}"
    );
}
