//! Static MongoDB stage/operator catalogs for query autocomplete. Port of `mongoOps.ts`.

/// One catalog entry: what is inserted (`label`) and a short description.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpEntry {
    pub label: &'static str,
    pub detail: Option<&'static str>,
}

const fn e(label: &'static str, detail: &'static str) -> OpEntry {
    OpEntry { label, detail: Some(detail) }
}

/// Aggregation pipeline stages (object-key position directly inside the pipeline array).
pub const PIPELINE_STAGES: &[OpEntry] = &[
    e("$match", "filter documents"),
    e("$group", "group by expression"),
    e("$project", "reshape fields"),
    e("$sort", "order documents"),
    e("$limit", "cap result count"),
    e("$skip", "skip N documents"),
    e("$unwind", "expand an array"),
    e("$lookup", "join another collection"),
    e("$count", "count documents"),
    e("$addFields", "add computed fields"),
    e("$set", "alias of $addFields"),
    e("$unset", "remove fields"),
    e("$facet", "multi-pipeline"),
    e("$bucket", "group into buckets"),
    e("$replaceRoot", "promote a subdocument"),
    e("$sample", "random sample"),
    e("$sortByCount", "group + count + sort"),
    e("$out", "write to a collection"),
    e("$merge", "merge into a collection"),
];

/// Query/filter operators (inside a condition object, e.g. under `$match`).
pub const QUERY_OPERATORS: &[OpEntry] = &[
    // Comparison
    e("$eq", "equals"),
    e("$ne", "not equal"),
    e("$gt", "greater than"),
    e("$gte", "greater or equal"),
    e("$lt", "less than"),
    e("$lte", "less or equal"),
    e("$in", "in array"),
    e("$nin", "not in array"),
    // Logical
    e("$and", "logical and"),
    e("$or", "logical or"),
    e("$not", "logical not"),
    e("$nor", "logical nor"),
    // Element
    e("$exists", "field exists"),
    e("$type", "BSON type"),
    // Evaluation
    e("$expr", "use an aggregation expression"),
    e("$jsonSchema", "validate against a JSON schema"),
    e("$mod", "modulo remainder"),
    e("$regex", "regular expression"),
    e("$text", "text search"),
    e("$where", "JavaScript expression"),
    // Array
    e("$all", "all elements match"),
    e("$elemMatch", "array element match"),
    e("$size", "array length"),
    // Bitwise
    e("$bitsAllClear", "all bit positions clear"),
    e("$bitsAllSet", "all bit positions set"),
    e("$bitsAnyClear", "any bit position clear"),
    e("$bitsAnySet", "any bit position set"),
    // Geospatial
    e("$geoIntersects", "geometry intersects"),
    e("$geoWithin", "geometry within a shape"),
    e("$near", "nearest, sorted by distance"),
    e("$nearSphere", "nearest on a sphere"),
];

/// Aggregation expression operators (value position inside expressions).
pub const EXPR_OPERATORS: &[OpEntry] = &[
    // Accumulators ($group / $bucket / $bucketAuto)
    e("$sum", "sum"),
    e("$avg", "average"),
    e("$min", "minimum"),
    e("$max", "maximum"),
    e("$first", "first value"),
    e("$last", "last value"),
    e("$push", "append to array"),
    e("$addToSet", "append distinct values to a set"),
    e("$count", "count of values in the group"),
    e("$mergeObjects", "merge documents"),
    e("$stdDevPop", "population standard deviation"),
    e("$stdDevSamp", "sample standard deviation"),
    e("$firstN", "first N values"),
    e("$lastN", "last N values"),
    e("$maxN", "N largest values"),
    e("$minN", "N smallest values"),
    // Arithmetic
    e("$add", "add numbers or add a date and a number"),
    e("$subtract", "subtract numbers or dates"),
    e("$multiply", "multiply numbers"),
    e("$divide", "divide numbers"),
    e("$mod", "modulo remainder"),
    e("$pow", "raise to an exponent"),
    e("$sqrt", "square root"),
    e("$abs", "absolute value"),
    e("$ceil", "round up"),
    e("$floor", "round down"),
    e("$round", "round to a place"),
    e("$trunc", "truncate to a place"),
    e("$exp", "e raised to the exponent"),
    e("$ln", "natural logarithm"),
    e("$log", "logarithm of a given base"),
    e("$log10", "base-10 logarithm"),
    // String
    e("$concat", "concat strings"),
    e("$toUpper", "uppercase"),
    e("$toLower", "lowercase"),
    e("$trim", "trim whitespace/chars from both ends"),
    e("$ltrim", "trim from the start"),
    e("$rtrim", "trim from the end"),
    e("$split", "split by a delimiter"),
    e("$strLenCP", "string length (code points)"),
    e("$substrCP", "substring (code points)"),
    e("$indexOfCP", "index of a substring (code points)"),
    e("$replaceOne", "replace the first match"),
    e("$replaceAll", "replace all matches"),
    e("$regexMatch", "test a regular expression"),
    e("$regexFind", "first regex match"),
    e("$regexFindAll", "all regex matches"),
    e("$toString", "convert to string"),
    // Array
    e("$arrayElemAt", "element at index"),
    e("$arrayToObject", "array of pairs to a document"),
    e("$objectToArray", "document to an array of pairs"),
    e("$concatArrays", "concat arrays"),
    e("$in", "value is in the array"),
    e("$indexOfArray", "index of a value in an array"),
    e("$isArray", "is this an array?"),
    e("$map", "map over an array"),
    e("$filter", "filter an array"),
    e("$reduce", "reduce an array to a value"),
    e("$reverseArray", "reverse an array"),
    e("$size", "array length"),
    e("$slice", "a sub-array"),
    e("$sortArray", "sort an array"),
    e("$range", "an array of a numeric range"),
    e("$zip", "merge arrays element-wise"),
    // Set
    e("$setEquals", "sets have the same elements"),
    e("$setIntersection", "elements in all sets"),
    e("$setDifference", "elements in the first, not the rest"),
    e("$setUnion", "elements in any set"),
    e("$setIsSubset", "first set is a subset of the second"),
    e("$anyElementTrue", "any element is true"),
    e("$allElementsTrue", "all elements are true"),
    // Conditional / boolean / comparison
    e("$cond", "conditional"),
    e("$ifNull", "default if null"),
    e("$switch", "branch on multiple conditions"),
    e("$and", "logical and"),
    e("$or", "logical or"),
    e("$not", "logical not"),
    e("$cmp", "-1/0/1 comparison"),
    e("$eq", "equals"),
    e("$ne", "not equal"),
    e("$gt", "greater than"),
    e("$gte", "greater or equal"),
    e("$lt", "less than"),
    e("$lte", "less or equal"),
    // Date
    e("$dateToString", "format a date"),
    e("$dateFromString", "parse a date"),
    e("$dateAdd", "add a unit of time"),
    e("$dateSubtract", "subtract a unit of time"),
    e("$dateDiff", "difference between two dates"),
    e("$dateTrunc", "truncate to a unit of time"),
    e("$dateFromParts", "build a date from parts"),
    e("$dateToParts", "break a date into parts"),
    e("$dayOfMonth", "day of the month"),
    e("$dayOfWeek", "day of the week"),
    e("$dayOfYear", "day of the year"),
    e("$hour", "hour"),
    e("$minute", "minute"),
    e("$second", "second"),
    e("$millisecond", "millisecond"),
    e("$month", "month"),
    e("$year", "year"),
    e("$week", "week of the year"),
    e("$isoWeek", "ISO week of the year"),
    e("$isoWeekYear", "ISO week year"),
    e("$isoDayOfWeek", "ISO day of the week"),
    // Type conversion
    e("$convert", "convert between types"),
    e("$toBool", "convert to boolean"),
    e("$toDate", "convert to date"),
    e("$toDecimal", "convert to decimal"),
    e("$toDouble", "convert to double"),
    e("$toInt", "convert to 32-bit int"),
    e("$toLong", "convert to 64-bit int"),
    e("$toObjectId", "convert to ObjectId"),
    e("$type", "BSON type as a string"),
    // Object / misc
    e("$getField", "get a field by name"),
    e("$setField", "set a field by name"),
    e("$literal", "return a value literally, no parsing"),
    e("$let", "define variables for an expression"),
];

/// Collection methods the Query editor's Run can execute (offered after `db.<coll>.`).
/// Deliberately omits the deprecated `count` alias even though Run still accepts it.
pub const COLLECTION_METHODS: &[OpEntry] = &[
    e("find", "query documents"),
    e("aggregate", "run a pipeline"),
    e("countDocuments", "count matching documents"),
    e("distinct", "distinct values of a field"),
    e("insertOne", "insert one document"),
    e("insertMany", "insert many documents"),
    e("updateOne", "update one document"),
    e("updateMany", "update many documents"),
    e("replaceOne", "replace one document"),
    e("deleteOne", "delete one document"),
    e("deleteMany", "delete many documents"),
];

/// Cursor methods offered after a cursor-returning call (`find(…).`/`aggregate(…).` and chains).
pub const CURSOR_METHODS: &[OpEntry] = &[
    e("sort", "order documents"),
    e("limit", "cap result count"),
    e("skip", "skip N documents"),
    e("projection", "select fields"),
    e("hint", "force an index"),
    e("maxTimeMS", "time limit (ms)"),
    e("count", "count matching documents"),
    e("size", "count after skip/limit"),
    e("toArray", "materialize to an array"),
    e("forEach", "iterate documents"),
    e("map", "transform each document"),
    e("hasNext", "are more documents available?"),
    e("next", "advance to the next document"),
    e("explain", "show the query plan"),
    e("pretty", "mongosh compatibility (no-op — results are already formatted)"),
];

/// Database-level methods offered after `db.` (alongside collection names).
pub const DB_METHODS: &[OpEntry] = &[
    e("getCollection", "collection by name"),
    e("getCollectionNames", "list collection names"),
    e("getCollectionInfos", "collection metadata"),
    e("runCommand", "run a raw command"),
    e("adminCommand", "run an admin command"),
    e("aggregate", "database-level pipeline"),
    e("stats", "database statistics"),
    e("createCollection", "create a collection"),
    e("createView", "create a view"),
    e("dropDatabase", "drop the database"),
    e("version", "server version"),
    e("hello", "server hello"),
    e("serverStatus", "server status"),
    e("currentOp", "in-progress operations"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn all_dollar(xs: &[OpEntry]) -> bool {
        xs.iter().all(|x| x.label.starts_with('$'))
    }
    fn unique(xs: &[OpEntry]) -> bool {
        xs.iter().map(|x| x.label).collect::<HashSet<_>>().len() == xs.len()
    }
    fn labels(xs: &[OpEntry]) -> Vec<&str> {
        xs.iter().map(|x| x.label).collect()
    }

    #[test]
    fn are_non_empty() {
        assert!(!PIPELINE_STAGES.is_empty() && !QUERY_OPERATORS.is_empty() && !EXPR_OPERATORS.is_empty());
    }
    #[test]
    fn every_label_is_dollar_prefixed() {
        assert!(all_dollar(PIPELINE_STAGES) && all_dollar(QUERY_OPERATORS) && all_dollar(EXPR_OPERATORS));
    }
    #[test]
    fn labels_are_unique_within_each_catalog() {
        assert!(unique(PIPELINE_STAGES) && unique(QUERY_OPERATORS) && unique(EXPR_OPERATORS));
    }
    #[test]
    fn includes_the_common_stages_and_operators() {
        for l in ["$match", "$group", "$lookup"] {
            assert!(labels(PIPELINE_STAGES).contains(&l));
        }
        for l in ["$gte", "$in", "$or"] {
            assert!(labels(QUERY_OPERATORS).contains(&l));
        }
        for l in ["$sum", "$cond"] {
            assert!(labels(EXPR_OPERATORS).contains(&l));
        }
    }
    #[test]
    fn collection_methods_non_empty_and_unique() {
        assert!(!COLLECTION_METHODS.is_empty());
        assert!(unique(COLLECTION_METHODS));
    }
    #[test]
    fn collection_methods_have_no_dollar_labels() {
        assert!(COLLECTION_METHODS.iter().all(|m| !m.label.starts_with('$')));
    }
    #[test]
    fn collection_methods_include_executables_and_omit_count() {
        let l = labels(COLLECTION_METHODS);
        for m in ["find", "aggregate", "countDocuments", "distinct", "insertOne", "deleteMany"] {
            assert!(l.contains(&m));
        }
        assert!(!l.contains(&"count"));
    }
}
