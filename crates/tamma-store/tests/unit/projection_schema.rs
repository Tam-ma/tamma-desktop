use super::*;

#[test]
fn each_reducer_spec_identifies_the_primary_key_of_its_migrated_table() {
    let mut conn = Connection::open_in_memory().expect("temporary database");
    crate::migrations::migrate(&mut conn).expect("migrated schema");
    for registered in PROJECTIONS {
        let definition = spec(registered.aggregate, registered.table, registered.id_column);
        let primary_key: String = conn
            .query_row(
                "SELECT name FROM pragma_table_info(?1) WHERE pk = 1",
                [definition.table],
                |row| row.get(0),
            )
            .expect("the registered table has a primary key");
        assert_eq!(
            primary_key, definition.id_column,
            "{}",
            definition.aggregate
        );
        assert_eq!(definition.max_schema_version, 1);
    }
}
