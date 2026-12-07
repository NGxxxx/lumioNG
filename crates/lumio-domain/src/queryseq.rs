//! Smallest positive integer not in use (for "Query #N" tab labels). Port of `queryseq.ts`.

pub fn next_query_seq(used: &[u32]) -> u32 {
    let mut n = 1;
    while used.contains(&n) {
        n += 1;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_1_when_none_are_used() {
        assert_eq!(next_query_seq(&[]), 1);
    }
    #[test]
    fn fills_the_lowest_gap() {
        assert_eq!(next_query_seq(&[1, 2, 4]), 3);
    }
    #[test]
    fn returns_max_plus_1_when_contiguous() {
        assert_eq!(next_query_seq(&[1, 2, 3]), 4);
    }
    #[test]
    fn reuses_a_freed_low_number() {
        assert_eq!(next_query_seq(&[2, 3]), 1);
    }
}
