//! Viterbi decoding of one beat period per analysis window (Stark, Davies & Plumbley 2009).

/// The most likely state sequence, one state per row of `log_likelihoods`.
///
/// `log_likelihoods[w][s]` is the log-likelihood of state `s` in window `w`;
/// `log_transition[i][j]` is the log-probability of moving from state `i` to state `j` between
/// consecutive windows. Every state is equally likely before the first window. Ties go to the
/// lower state.
pub(crate) fn decode(log_likelihoods: &[Vec<f64>], log_transition: &[Vec<f64>]) -> Vec<usize> {
    let Some((first, rest)) = log_likelihoods.split_first() else {
        return Vec::new();
    };
    let mut score = first.clone();
    let mut back: Vec<Vec<usize>> = Vec::with_capacity(rest.len());
    for likelihood in rest {
        let mut from = vec![0; score.len()];
        let next = (0..score.len())
            .map(|j| {
                let arrivals: Vec<f64> = score
                    .iter()
                    .zip(log_transition)
                    .map(|(s, row)| s + row[j])
                    .collect();
                from[j] = argmax(&arrivals);
                arrivals[from[j]] + likelihood[j]
            })
            .collect();
        back.push(from);
        score = next;
    }
    let mut state = argmax(&score);
    let mut path = vec![state];
    for from in back.iter().rev() {
        state = from[state];
        path.push(state);
    }
    path.reverse();
    path
}

/// Index of the largest value; ties go to the lowest index.
pub(crate) fn argmax(values: &[f64]) -> usize {
    values
        .iter()
        .enumerate()
        .fold(
            (0, f64::NEG_INFINITY),
            |acc, (i, &v)| {
                if v > acc.1 { (i, v) } else { acc }
            },
        )
        .0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ln(rows: &[&[f64]]) -> Vec<Vec<f64>> {
        rows.iter()
            .map(|row| row.iter().map(|p| p.ln()).collect())
            .collect()
    }

    #[test]
    fn follows_the_evidence_when_transitions_are_free() {
        let likelihoods = ln(&[&[0.7, 0.3], &[0.2, 0.8], &[0.6, 0.4]]);
        let free = ln(&[&[0.5, 0.5], &[0.5, 0.5]]);
        assert_eq!(decode(&likelihoods, &free), [0, 1, 0]);
    }

    #[test]
    fn sticky_transitions_override_one_dissenting_window() {
        let likelihoods = ln(&[&[0.7, 0.3], &[0.4, 0.6], &[0.7, 0.3]]);
        let sticky = ln(&[&[0.9, 0.1], &[0.1, 0.9]]);
        assert_eq!(decode(&likelihoods, &sticky), [0, 0, 0]);
    }

    #[test]
    fn no_windows_decode_to_an_empty_path() {
        assert!(decode(&[], &ln(&[&[1.0]])).is_empty());
    }
}
