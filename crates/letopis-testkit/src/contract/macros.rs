//! The `store_contract_tests!` macro: one `#[tokio::test]` per contract test,
//! generated for the store implementations that call it. The contract modules and the
//! shared helpers live in [`super`]; the macro only names them.

/// Generates one `#[tokio::test]` per contract test, grouped in modules named like the contract
/// modules (`captures::save_and_get`), so `cargo test -- captures::` runs one group.
///
/// `$make` is an async block returning `Option<impl FullStore>`; `None` skips the test with a
/// message. With no module list, every group is generated; with a list (`; captures, misc`),
/// only those. The calling crate needs `tokio` (`macros`, `rt`) as a dev-dependency.
#[macro_export]
macro_rules! store_contract_tests {
    ($make:expr) => {
        $crate::store_contract_tests!(
            $make;
            captures, knowledge, collections, jobs, search, misc, review, proposals, calls, golden,
            metrics, mentions, pages, attention, attention_messages, vocab, api_clients,
            settings, secrets, plugins, passive,
            web_auth, app_chat
        );
    };
    ($make:expr; $($group:ident),+ $(,)?) => {
        $( $crate::store_contract_tests!(@group $make; $group); )+
    };
    (@group $make:expr; attention) => {
        $crate::store_contract_tests!(@tests $make; attention;
            record_and_answer_round_trip, asks_since_is_a_window_oldest_first);
    };
    (@group $make:expr; attention_messages) => {
        $crate::store_contract_tests!(@tests $make; attention_messages;
            asks_for_message_returns_one_messages_asks_in_order,
            asks_for_message_finds_the_same_id_per_channel);
    };
    (@group $make:expr; captures) => {
        $crate::store_contract_tests!(@tests $make; captures;
            save_and_get, enrichment_and_status, recent_is_newest_first_and_bounded,
            saved_since_filters_by_save_time, file_duration_round_trips,
            api_sources_round_trip, telegram_source_round_trips, app_source_round_trips,
            plugin_source_round_trips, sensitive_capture_round_trips,
            a_queued_capture_has_its_job_and_note, a_failing_job_insert_saves_nothing,
            unprocessed_captures_are_found_by_state,
            count_captures_since_counts_by_said_at_inclusive,
            count_unprocessed_captures_matches_the_unprocessed_list,
            imported_captures_returns_only_the_prefix,
            add_image_note_appends_replaces_and_keeps_the_status,
            set_enrichment_keeps_status_error_and_processed_at);
    };
    (@group $make:expr; knowledge) => {
        $crate::store_contract_tests!(@tests $make; knowledge;
            create_with_new_refs, a_dormant_import_keeps_the_source_time,
            invalid_set_writes_nothing, update_rewrites_and_clears,
            confirmed_items_refuse_model_runs, remove_hides_from_default_lists,
            merge_topics_renames_everywhere, links_both_directions, undo_run_restores_everything,
            undo_single_change, a_sensitivity_patch_applies_and_undoes, history_and_runs,
            a_redone_run_reads_as_in_effect, a_redone_run_can_be_undone_again,
            every_undo_row_names_what_it_undid,
            undo_of_an_update_drops_the_evidence_the_run_added,
            evidence_stays_until_every_run_of_that_capture_is_undone,
            undo_keeps_evidence_the_log_did_not_add,
            a_later_captures_evidence_survives_an_earlier_undo,
            undoing_the_undo_restores_the_evidence_and_the_next_undo_drops_it,
            a_redone_run_still_counts_as_adding_the_evidence,
            undo_of_a_single_update_takes_the_evidence_off_and_the_redo_restores_it,
            drop_evidence_leaves_a_standing_source_alone,
            the_log_has_no_say_for_a_create_added_source,
            redo_of_a_create_brings_the_item_back_as_it_was,
            redo_of_one_create_change_brings_only_that_item_back,
            redo_replays_two_updates_of_one_item_in_order,
            redo_of_a_create_leaves_the_retracted_blocks_restored,
            redo_of_a_run_brings_back_its_items_and_the_link_between_them,
            a_redo_whose_link_a_new_run_added_succeeds,
            redo_refuses_an_item_changed_since_and_writes_nothing,
            redo_refuses_an_item_status_changed_while_undone,
            evidence_alone_is_no_change_for_a_redo,
            evidence_detached_with_the_undo_stays_out_of_the_redo_check,
            undo_of_an_owners_first_edit_keeps_confirmed_for_the_second,
            undo_keeps_a_later_edit_to_another_field,
            undo_of_a_title_keeps_a_later_raised_sensitivity,
            undo_of_a_topic_merge_keeps_a_later_title,
            undo_of_a_text_change_lists_the_item_for_embedding,
            redo_keeps_an_edit_made_while_undone,
            undo_is_blocked_by_a_later_change_to_the_same_field_and_names_it,
            undo_of_a_create_is_blocked_by_a_later_edit,
            a_later_change_that_was_undone_does_not_block,
            a_redone_later_change_blocks_again,
            a_run_that_changed_one_field_twice_undoes_whole,
            undo_of_a_raise_alone_restores_normal,
            undo_of_a_raise_keeps_sensitive_under_a_later_edit_until_that_is_undone,
            undo_writes_updated_at_truncated,
            nanosecond_times_read_back_truncated,
            dormant_since_marks_when_an_item_was_put_aside,
            undo_of_a_title_change_keeps_dormant_since,
            redo_of_a_put_aside_gives_the_original_time,
            undoing_a_filing_takes_the_checks_fixes_with_it,
            redoing_that_undo_brings_all_of_it_back, an_owner_edit_blocks_the_whole_filing_undo,
            a_filing_undone_redone_and_undone_again,
            a_check_already_undone_is_left_alone_and_a_redone_one_is_taken,
            a_filing_target_needs_the_runs_capture,
            an_owner_run_with_the_same_capture_blocks_the_filing_undo,
            a_filing_undo_retracts_a_pages_block_and_its_undo_brings_it_back,
            a_filing_undo_takes_only_the_rows_still_in_effect,
            a_check_set_for_an_undone_filing_is_refused,
            queries_filter_and_order,
            topics_filter_is_an_or, stale_or_dormant_filter, topics_count_live_items,
            count_live_items_matches_the_default_list,
            list_items_offset_skips_the_newest, list_items_offset_and_limit_page_without_overlap,
            list_items_without_removed_counts_only_what_is_left, offset_past_the_end_is_empty,
            topics_visible_hides_topics_only_sensitive_items_carry,
            list_items_sensitivity_filter_applies_before_the_limit,
            topics_visible_counts_only_normal_items_for_a_shared_topic,
            topics_visible_with_sensitive_included_equals_topics,
            waiting_on_values_groups_counts_and_bounds, item_changes_batches_the_scan,
            runs_changes_returns_each_runs_rows_in_the_order_asked,
            links_of_returns_each_current_link_once,
            has_waiting_on_filters_and_bounds, persons_filter_is_an_or,
            moves_since_reads_move_rows, repeat_round_trips, aliases_round_trip,
            thing_round_trip, bodies_containing_reads_every_status);
    };
    (@group $make:expr; collections) => {
        $crate::store_contract_tests!(@tests $make; collections;
            create_and_list_with_counts, collection_items_and_collections_of,
            undo_of_create_removes_the_collection_and_members, undo_of_add_removes_just_that_one,
            a_duplicate_name_is_refused, removed_members_do_not_count,
            sticky_sensitivity_follows_the_ops, re_add_of_an_existing_member_writes_no_row,
            non_ascii_duplicate_names_conflict, undo_after_a_later_run_touched_the_collection,
            undo_of_a_create_after_a_later_add_is_no_error,
            a_sensitive_member_raises_a_normal_collection,
            redo_of_a_collection_run_restores_it_with_its_members,
            redo_of_a_collection_run_undone_again_takes_it_out,
            redo_refuses_a_collection_name_taken_since, redo_of_an_add_puts_the_member_back,
            redo_keeps_a_sensitive_collection_sensitive,
            redo_raises_a_collection_for_a_member_made_sensitive,
            redo_raises_a_collection_for_a_sensitive_add,
            redo_of_a_remove_takes_the_member_out_again, redo_of_an_add_already_there_succeeds,
            redo_refuses_an_add_to_a_deleted_collection);
    };
    (@group $make:expr; jobs) => {
        $crate::store_contract_tests!(@tests $make; jobs;
            enqueue_claim_complete, unique_key_while_queued, seen_across_states,
            claim_respects_time_kind_and_lease, retry_and_give_up,
            claim_kind_filter_keeps_lanes_disjoint, queued_counts_only_due_jobs,
            queued_since_counts_unfinished_created_after,
            a_given_up_job_finishes_at_the_time_given,
            reschedule_leaves_attempts_alone, active_counts_queued_and_running,
            a_job_whose_last_attempt_died_is_given_up,
            a_given_up_job_after_a_long_downtime_stays_visible,
            earliest_run_at_after_looks_strictly_ahead,
            overview_counts_queued_running_done_and_failed,
            overview_counts_a_retrying_job_as_queued_not_failed,
            an_exhausted_retry_is_failed, overview_hides_old_finishes,
            overview_lists_failed_newest_first_with_the_error_and_the_limit,
            overview_cuts_a_long_error_to_500_characters,
            overview_is_empty_for_an_empty_queue, overview_counts_are_sorted_by_kind);
    };
    (@group $make:expr; search) => {
        $crate::store_contract_tests!(@tests $make; search;
            text_search_keeps_short_names, search_filters,
            search_hides_closed_items_unless_asked, search_topic_filter_narrows,
            search_without_removed_leaves_removed_out, search_normal_only_skips_sensitive,
            embeddings_lifecycle,
            a_vector_of_old_text_is_not_stored, embeddings_skip_sensitive,
            raising_an_item_drops_its_vector, a_sensitive_item_takes_no_vector,
            vector_search_ranks_closest_first,
            vector_search_uses_the_newest_vector_of_the_query_dimension,
            rrf_fusion_mixes_the_arms, search_date_window, search_window_uses_stated_time,
            search_ties_come_newest_first, vector_ties_come_newest_first,
            similar_items_applies_floor_and_filters);
    };
    (@group $make:expr; misc) => {
        $crate::store_contract_tests!(@tests $make; misc;
            preferences, vocabulary_replaces_same_heard, turns_window,
            turns_after_returns_the_oldest_and_keeps_ties_together,
            an_assistant_turn_is_stored_and_read_back, add_turn_once_keeps_one_row,
            a_turn_keeps_its_sensitivity, raising_turns_by_capture_is_scoped_and_raise_only,
            raising_turns_by_id_is_scoped, raising_a_capture_is_raise_only,
            recent_turns_excluding_skips_prefixes_and_exact_names,
            kv_get_many_returns_the_keys_that_exist);
    };
    (@group $make:expr; api_clients) => {
        $crate::store_contract_tests!(@tests $make; api_clients;
            add_then_find_by_hash, unknown_hash_finds_nothing,
            a_revoked_client_is_listed_but_not_found, duplicate_name_is_refused,
            revoke_unknown_or_twice_is_false, calls_come_back_newest_first_with_a_limit,
            scopes_round_trip,
            setting_scopes_and_trust_updates_in_place);
    };
    (@group $make:expr; settings) => {
        $crate::store_contract_tests!(@tests $make; settings;
            set_section_logs_the_change, setting_again_links_before, removing_a_section,
            a_non_object_value_is_refused, undo_restores_the_previous_value,
            undo_after_a_newer_change_conflicts, undo_twice_conflicts_and_redo_works,
            undo_of_an_unknown_id_is_not_found, history_is_newest_first_with_a_limit);
    };
    (@group $make:expr; secrets) => {
        $crate::store_contract_tests!(@tests $make; secrets;
            put_then_get_returns_the_bytes, put_again_replaces_and_keeps_created_at,
            secrets_are_sorted_by_name, delete_says_whether_it_existed,
            a_bad_name_is_refused);
    };
    (@group $make:expr; plugins) => {
        $crate::store_contract_tests!(@tests $make; plugins;
            approve_then_read, approving_again_replaces, approvals_are_sorted_by_name);
    };
    (@group $make:expr; passive) => {
        $crate::store_contract_tests!(@tests $make; passive;
            upsert_inserts_then_the_same_batch_is_all_unchanged,
            a_changed_title_updates_only_that_record,
            search_finds_words_in_title_and_text_not_location,
            host_and_path_words_split_their_parts,
            search_ranks_more_words_first_and_ties_newest_first,
            search_honours_kind_since_until_and_limit,
            delete_passive_by_client_and_kind_removes_only_those,
            delete_passive_keys_removes_only_the_named_keys,
            delete_passive_keys_goes_past_the_bind_parameter_limit,
            count_passive_filters_by_client_kind_and_location,
            stats_count_and_last_from_updated_at,
            a_record_is_stored_sensitive);
    };
    (@group $make:expr; app_chat) => {
        $crate::store_contract_tests!(@tests $make; app_chat;
            add_then_read_back, ids_and_seqs_only_grow,
            edit_replaces_text_and_buttons_and_bumps_seq, an_empty_edit_text_keeps_the_text,
            reactions_add_once_and_remove, after_returns_new_and_changed_rows_oldest_first,
            recent_is_the_newest_n_in_conversation_order, before_is_exclusive_and_takes_the_newest,
            the_same_key_gives_the_same_row, the_same_key_in_another_channel_is_another_row,
            a_row_that_was_never_handled_is_handled_on_resend, channels_are_separate,
            max_seq_is_zero_when_empty, unknown_ids_are_not_found, a_bad_channel_is_invalid,
            limits_are_clamped, buttons_lines_and_images_round_trip);
    };
    (@group $make:expr; vocab) => {
        $crate::store_contract_tests!(@tests $make; vocab; remove_vocabulary_forgets_one_entry);
    };
    (@group $make:expr; mentions) => {
        $crate::store_contract_tests!(@tests $make; mentions; mentions_round_trip);
    };
    (@group $make:expr; pages) => {
        $crate::store_contract_tests!(@tests $make; pages;
            create_and_read_round_trip, one_page_per_scope, update_bumps_version_and_logs,
            apply_if_unchanged_writes_at_the_expected_version,
            apply_if_unchanged_refuses_a_moved_or_missing_page_and_writes_nothing,
            undo_of_update_restores_the_page, undo_of_create_deletes_the_page,
            an_update_over_sensitive_items_stays_sensitive,
            retraction_removes_blocks_of_dead_items, retraction_follows_supersede,
            retraction_reaches_archived_pages, a_retraction_row_takes_the_next_op_index,
            undo_of_a_create_retracts_the_blocks_citing_it,
            waiting_on_filter_lists_only_matching, page_proposal_accept_creates_the_page,
            set_owner_writes_and_undoes_the_marker, redo_refuses_a_page_scope_taken_since,
            redo_refuses_a_page_changed_since,
            redo_of_two_updates_of_one_page_keeps_the_second_state,
            redo_keeps_a_page_refreshed_after_the_retraction,
            redo_keeps_a_page_made_sensitive_after_the_retraction,
            undo_of_only_a_kept_retraction_is_a_changed,
            undo_of_a_run_whose_other_rows_are_redone_is_a_changed,
            redo_refuses_an_owner_changed_since,
            undo_of_the_owner_marker_is_blocked_by_a_later_one,
            the_owner_row_records_the_resolved_owner,
            undo_of_the_owner_marker_refuses_a_value_it_never_left,
            undo_of_an_archive_keeps_a_later_refresh,
            undo_of_a_refresh_is_blocked_by_a_newer_refresh,
            undo_of_a_page_change_never_lowers_the_version_or_sensitivity,
            undo_of_a_remove_keeps_a_page_refreshed_since,
            undo_of_a_refresh_with_a_real_clock_time,
            undo_of_a_mixed_refresh_with_a_real_clock_time_goes_back,
            undo_of_a_due_time_with_a_real_clock_time,
            redo_of_a_mixed_run_refresh_keeps_the_newer_page,
            a_normal_page_about_a_sensitive_person_reads_sensitive,
            a_normal_page_about_a_sensitive_project_reads_sensitive,
            a_page_citing_a_sensitive_item_in_its_second_section_reads_sensitive,
            an_item_raised_then_lowered_leaves_the_page_normal_again,
            a_stored_sensitive_page_stays_sensitive, a_removed_cited_item_still_counts,
            a_removed_person_still_raises_the_page_about_them,
            an_id_with_no_row_takes_the_stored_level,
            the_list_keeps_each_pages_own_level_and_its_order,
            every_read_method_returns_the_worked_out_level,
            undo_and_redo_of_a_page_change_keep_the_stored_level);
    };
    (@group $make:expr; review) => {
        $crate::store_contract_tests!(@tests $make; review;
            unknown_items_are_default, mark_shown_counts, skips_count_and_reset,
            snooze_and_background_round_trip, mark_nudged_round_trip);
    };
    (@group $make:expr; proposals) => {
        $crate::store_contract_tests!(@tests $make; proposals;
            add_get_open_decide, dedupe_covers_open_deferred_and_rejected,
            decide_twice_is_a_conflict, deferred_re_offers_after_seven_days,
            a_deferred_proposal_can_go_stale_inside_its_wait,
            the_caps_are_enforced, undecided_sees_open_and_deferred_only,
            a_rejected_project_summary_does_not_block,
            a_rejected_same_person_never_comes_back,
            proposals_about_matches_by_scope_or_evidence_and_nothing_else,
            accepted_sees_the_accepted_of_one_kind_only,
            stale_sees_the_stale_of_one_kind_only,
            a_stale_proposal_does_not_block,
            an_item_filed_for_a_removed_person_makes_it_stale,
            a_person_remove_with_a_linked_item_outside_the_change_set_applies,
            a_failed_apply_leaves_the_proposal_decidable,
            the_basis_rule_ignores_unrelated_tidy_changes,
            a_changed_target_field_makes_the_proposal_stale,
            an_update_under_a_removed_project_is_stale,
            a_conflict_from_the_apply_is_an_error_not_already_decided);
    };
    (@group $make:expr; calls) => {
        $crate::store_contract_tests!(@tests $make; calls;
            call_spend_sums_priced_and_counts_unpriced,
            usage_groups_by_local_day_role_provider_model,
            usage_of_an_empty_window_is_empty,
            usage_window_is_half_open,
            usage_orders_names_by_bytes,
            usage_groups_providers_apart,
            usage_in_a_zone_without_a_name_groups_as_utc,
            usage_sums_every_call_in_one_group,
            usage_sums_tokens_and_leaves_unknown_counts_out);
    };
    (@group $make:expr; golden) => {
        $crate::store_contract_tests!(@tests $make; golden;
            add_and_list_round_trip, remove_deletes_one, the_caps_are_enforced,
            golden_count_follows_add_and_remove,
            turns_before_window, the_same_run_cannot_save_two_cases,
            proposal_rates_count_decided_and_undecided);
    };
    (@group $make:expr; metrics) => {
        $crate::store_contract_tests!(@tests $make; metrics;
            correction_metrics_counts_edited_and_undone, correction_metrics_weeks_are_utc,
            correction_metrics_edited_then_removed_counts_undone_only,
            correction_metrics_rules_are_pinned);
    };
    (@group $make:expr; web_auth) => {
        $crate::store_contract_tests!(@tests $make; web_auth;
            credentials_are_none_before_init,
            put_credentials_stores_the_hash_and_resets_the_rest,
            put_credentials_deletes_every_session,
            claim_totp_step_accepts_a_newer_step_once,
            use_recovery_code_works_once,
            failures_lock_after_the_limit,
            a_failure_while_locked_changes_nothing,
            a_failure_after_the_lock_ran_out_counts_again,
            record_failure_without_credentials_is_a_no_op,
            clear_failures_resets_the_count_and_the_lock,
            a_session_reads_back_as_stored,
            touch_moves_last_seen_only,
            set_show_sensitive_flips_the_flag,
            replace_session_swaps_atomically,
            delete_session_says_whether_it_existed,
            list_sessions_is_newest_first,
            delete_with_prefix_removes_only_matching_hashes,
            delete_all_sessions_returns_the_count,
            concurrent_failures_are_all_counted,
            a_concurrent_claim_has_one_winner,
            duplicate_recovery_hashes_are_a_conflict,
            insert_session_with_an_existing_hash_is_a_conflict,
            replace_onto_an_existing_hash_is_a_conflict_and_keeps_the_old);
    };
    (@tests $make:expr; $group:ident; $($name:ident),+ $(,)?) => {
        mod $group {
            #[allow(unused_imports, reason = "every generated group imports the whole contract scope; a group may not use all of it")]
            use super::*;
            $(
                #[::tokio::test]
                async fn $name() {
                    match $make.await {
                        Some(store) => $crate::contract::$group::$name(&store).await,
                        None => eprintln!("skipped: no store for this test"),
                    }
                }
            )+
        }
    };
}
