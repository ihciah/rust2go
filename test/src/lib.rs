mod user;

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::user::*;

    struct AtomicCounter {
        count: AtomicU64,
    }

    impl G2RCounter for AtomicCounter {
        fn incr(&self, by: u64) -> u64 {
            self.count.fetch_add(by, Ordering::SeqCst) + by
        }

        fn current(&self) -> u64 {
            self.count.load(Ordering::SeqCst)
        }
    }

    #[test]
    fn echo() {
        assert_eq!(TestCallImpl::ping(1995), 1995);
    }

    #[test]
    fn ping_zero() {
        assert_eq!(TestCallImpl::ping(0), 0);
    }

    #[test]
    fn ping_max() {
        let max = usize::MAX;
        assert_eq!(TestCallImpl::ping(max), max);
    }

    #[monoio::test(timer_enabled = true)]
    async fn login() {
        macro_rules! login {
            ($id:expr, $name:expr, $pass:expr, $message: expr) => {{
                let r = TestCallImpl::login(&LoginRequest {
                    user: User {
                        id: $id,
                        name: $name,
                        age: 0,
                    },
                    password: $pass.to_string(),
                });
                assert_eq!(r.message, $message);
                r.succ
            }};
        }
        // Basic login tests
        assert!(login!(1, String::new(), "test_psw", "login success"));
        assert!(login!(0, "test".to_string(), "test_psw", "login success"));
        assert!(!login!(1, String::new(), "wrong_psw", "invalid password"));
        assert!(!login!(100, String::new(), "", "user not exist"));

        // Edge cases
        assert!(!login!(0, "".to_string(), "", "user not exist")); // Empty username and password
        assert!(!login!(0, "test".to_string(), "", "invalid password")); // Empty password
        assert!(!login!(0, "".to_string(), "test_psw", "user not exist")); // Empty username

        // Logout test
        TestCallImpl::logout(&User {
            id: 1,
            name: String::new(),
            age: 0,
        });
    }

    #[monoio::test(timer_enabled = true)]
    async fn login_token() {
        let success_resp = TestCallImpl::login(&LoginRequest {
            user: User {
                id: 1,
                name: String::new(),
                age: 0,
            },
            password: "test_psw".to_string(),
        });
        assert!(success_resp.succ);
        assert!(!success_resp.token.is_empty());

        let failure_resp = TestCallImpl::login(&LoginRequest {
            user: User {
                id: 1,
                name: String::new(),
                age: 0,
            },
            password: "wrong_psw".to_string(),
        });
        assert!(!failure_resp.succ);
        assert!(failure_resp.token.is_empty());
    }

    #[monoio::test(timer_enabled = true)]
    async fn add_friends() {
        // Invalid token test
        let wrong_token_req = unsafe {
            TestCallImpl::add_friends(&FriendsListRequest {
                token: vec![],
                user_ids: vec![],
            })
        }
        .await;
        assert!(wrong_token_req.users.is_empty());

        // Invalid user IDs test
        let no_valid_users_req = unsafe {
            TestCallImpl::add_friends(&FriendsListRequest {
                token: vec![6, 6, 6],
                user_ids: vec![100, 101, 102],
            })
        }
        .await;
        assert!(no_valid_users_req.users.is_empty());

        // Valid request test
        let valid_req = unsafe {
            TestCallImpl::add_friends(&FriendsListRequest {
                token: vec![6, 6, 6],
                user_ids: vec![1, 2, 3],
            })
        }
        .await;
        assert_eq!(
            valid_req.users.iter().map(|u| u.id).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );

        // Duplicate user IDs test
        let duplicate_req = unsafe {
            TestCallImpl::add_friends(&FriendsListRequest {
                token: vec![6, 6, 6],
                user_ids: vec![1, 1, 1], // Duplicate user IDs
            })
        }
        .await;
        assert_eq!(
            duplicate_req.users.iter().map(|u| u.id).collect::<Vec<_>>(),
            vec![1]
        );

        // Empty user list test
        let empty_req = unsafe {
            TestCallImpl::add_friends(&FriendsListRequest {
                token: vec![6, 6, 6],
                user_ids: vec![],
            })
        }
        .await;
        assert!(empty_req.users.is_empty());

        // Test with maximum number of users
        let max_users_req = unsafe {
            TestCallImpl::add_friends(&FriendsListRequest {
                token: vec![6, 6, 6],
                user_ids: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10], // Test with 10 users
            })
        }
        .await;
        assert_eq!(
            max_users_req.users.iter().map(|u| u.id).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
    }

    #[monoio::test(timer_enabled = true)]
    async fn delete_friends() {
        // Add some friends first
        unsafe {
            TestCallImpl::add_friends(&FriendsListRequest {
                token: vec![6, 6, 6],
                user_ids: vec![1, 2, 3],
            })
        }
        .await;

        // Normal deletion test
        let valid_req = TestCallImpl::delete_friends(FriendsListRequest {
            token: vec![6, 6, 6],
            user_ids: vec![1, 3],
        })
        .await;
        assert_eq!(
            valid_req.users.iter().map(|u| u.id).collect::<Vec<_>>(),
            vec![1, 3]
        );

        // Delete non-existent users test
        let non_exist_req = TestCallImpl::delete_friends(FriendsListRequest {
            token: vec![6, 6, 6],
            user_ids: vec![100, 101],
        })
        .await;
        assert!(non_exist_req.users.is_empty());

        // Delete empty list test
        let empty_req = TestCallImpl::delete_friends(FriendsListRequest {
            token: vec![6, 6, 6],
            user_ids: vec![],
        })
        .await;
        assert!(empty_req.users.is_empty());

        // Invalid token test
        let invalid_token_req = TestCallImpl::delete_friends(FriendsListRequest {
            token: vec![],
            user_ids: vec![1, 2],
        })
        .await;
        assert!(invalid_token_req.users.is_empty());

        // Test deleting all friends
        let delete_all_req = TestCallImpl::delete_friends(FriendsListRequest {
            token: vec![6, 6, 6],
            user_ids: vec![1, 2, 3],
        })
        .await;
        assert_eq!(
            delete_all_req
                .users
                .iter()
                .map(|u| u.id)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
    }

    #[monoio::test(timer_enabled = true)]
    async fn pm_friends() {
        // Add some friends first
        unsafe {
            TestCallImpl::add_friends(&FriendsListRequest {
                token: vec![6, 6, 6],
                user_ids: vec![1, 2, 3],
            })
        }
        .await;

        // Normal message sending test
        let (valid_req, _) = TestCallImpl::pm_friend(PMFriendRequest {
            token: vec![6, 6, 6],
            user_id: 1,
            message: "hello".into(),
        })
        .await;
        assert!(valid_req.succ);

        // Send to non-existent user test
        let (invalid_req, _) = TestCallImpl::pm_friend(PMFriendRequest {
            token: vec![6, 6, 6],
            user_id: 8,
            message: "hello".into(),
        })
        .await;
        assert!(!invalid_req.succ);

        // Invalid token test
        let (invalid_token_req, _) = TestCallImpl::pm_friend(PMFriendRequest {
            token: vec![],
            user_id: 1,
            message: "hello".into(),
        })
        .await;
        assert!(!invalid_token_req.succ);

        // Empty message test
        let (empty_msg_req, _) = TestCallImpl::pm_friend(PMFriendRequest {
            token: vec![6, 6, 6],
            user_id: 1,
            message: "".into(),
        })
        .await;
        assert!(empty_msg_req.succ);

        // Test with long message
        let long_msg = "a".repeat(1000); // Create a 1000-character message
        let (long_msg_req, _) = TestCallImpl::pm_friend(PMFriendRequest {
            token: vec![6, 6, 6],
            user_id: 1,
            message: long_msg,
        })
        .await;
        assert!(long_msg_req.succ);

        // Test sending to multiple users
        for user_id in 1..=3 {
            let (multi_user_req, _) = TestCallImpl::pm_friend(PMFriendRequest {
                token: vec![6, 6, 6],
                user_id,
                message: "test message".into(),
            })
            .await;
            assert!(multi_user_req.succ);
        }
    }

    #[monoio::test(timer_enabled = true)]
    async fn test_user_operations_sequence() {
        // Test a complete sequence of user operations
        // 1. Login
        let login_resp = TestCallImpl::login(&LoginRequest {
            user: User {
                id: 1,
                name: String::new(),
                age: 0,
            },
            password: "test_psw".to_string(),
        });
        assert!(login_resp.succ);

        // 2. Add friends
        let add_friends_resp = unsafe {
            TestCallImpl::add_friends(&FriendsListRequest {
                token: vec![6, 6, 6],
                user_ids: vec![2, 3],
            })
        }
        .await;
        assert_eq!(
            add_friends_resp
                .users
                .iter()
                .map(|u| u.id)
                .collect::<Vec<_>>(),
            vec![2, 3]
        );

        // 3. Send messages
        for user_id in 2..=3 {
            let (pm_resp, _) = TestCallImpl::pm_friend(PMFriendRequest {
                token: vec![6, 6, 6],
                user_id,
                message: "test message".into(),
            })
            .await;
            assert!(pm_resp.succ);
        }

        // 4. Delete some friends
        let delete_resp = TestCallImpl::delete_friends(FriendsListRequest {
            token: vec![6, 6, 6],
            user_ids: vec![2],
        })
        .await;
        assert_eq!(
            delete_resp.users.iter().map(|u| u.id).collect::<Vec<_>>(),
            vec![2]
        );

        // 5. Logout
        TestCallImpl::logout(&User {
            id: 1,
            name: String::new(),
            age: 0,
        });
    }

    #[monoio::test(timer_enabled = true)]
    async fn test_multi_param_function() {
        // Test function with multiple parameters to ensure all parameters get & prefix
        let user = User {
            id: 1,
            name: "test_user".to_string(),
            age: 25,
        };
        let message = "test message".to_string();
        let token = vec![1, 2, 3, 4, 5];

        let response = unsafe { TestCallImpl::multi_param_test(&user, &message, &token).await };

        // Verify the response (implementation will be provided by Go side)
        // For now, we just ensure the function can be called without panic
        assert!(!response.message.is_empty());
    }

    #[monoio::test(timer_enabled = true)]
    async fn oneway_mem_call() {
        // Oneway #[mem] calls are processed asynchronously by the Go side:
        // the ring handler decodes the parameters, invokes the Go impl and
        // acks with a DROP payload that frees the boxed parameters. The Go
        // impl counts every invocation; polling through the sync getter
        // asserts the calls were actually delivered — a regression to the
        // ack-only stub would never increment the counter.
        let before = TestCallImpl::oneway_ping_count();
        let user = User {
            id: 7,
            name: "oneway".to_string(),
            age: 1,
        };
        unsafe { TestCallImpl::oneway_ping(&user) };
        unsafe { TestCallImpl::oneway_ping(&user) };
        for _ in 0..250 {
            if TestCallImpl::oneway_ping_count() == before + 2 {
                break;
            }
            monoio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(TestCallImpl::oneway_ping_count(), before + 2);
    }

    #[test]
    fn test_type_alias() {
        let resp = TestCallImpl::get_balance(&BalanceRequest {
            user_id: 42,
            friend_ids: vec![1, 2, 3],
        });
        assert_eq!(resp.user_id, 42);
        assert_eq!(resp.balance, 4200);
    }

    #[monoio::test(timer_enabled = true)]
    async fn test_type_alias_async() {
        let total: UserId = TestCallImpl::transfer(20, 22).await;
        assert_eq!(total, 42);
    }

    // The cgo_* responses hold Go pointers, which cgo's default pointer check
    // used to reject by aborting the process.
    #[test]
    fn cgo_callback_string_and_bytes() {
        let resp = TestCallImpl::cgo_login(&LoginRequest {
            user: User {
                id: 1,
                name: String::new(),
                age: 0,
            },
            password: "test_psw".to_string(),
        });
        assert!(resp.succ);
        assert_eq!(resp.message, "login success");
        assert_eq!(resp.token, [6, 6, 6]);
    }

    #[monoio::test(timer_enabled = true)]
    async fn cgo_callback_async_list_of_structs() {
        let resp = TestCallImpl::cgo_add_friends(FriendsListRequest {
            token: vec![6, 6, 6],
            user_ids: vec![1, 2, 3],
        })
        .await;
        let names: Vec<_> = resp.users.iter().map(|u| u.name.as_str()).collect();
        assert_eq!(names, ["test", "test2", "test3"]);
    }

    #[monoio::test(timer_enabled = true)]
    async fn test_optional() {
        let req = Optional { optional: None };
        let res = TestCallImpl::optional_test(req);
        assert_eq!(res.optional, None);

        let req = Optional {
            optional: Some("yes".to_string()),
        };
        let res = TestCallImpl::optional_test(req);
        assert_eq!(res.optional, Some("yes".to_string()));
    }

    #[test]
    fn lists_have_the_layout_go_expects() {
        let reordered = vec![
            Reordered {
                kind: 1,
                size: 1_000_000,
                flag: 2,
            },
            Reordered {
                kind: 3,
                size: 2_000_000,
                flag: 4,
            },
        ];
        let over_aligned = vec![OverAligned { id: 5, tag: 6 }, OverAligned { id: 7, tag: 8 }];
        let references = vec![&reordered[1], &reordered[0]];
        assert_eq!(
            TestCallImpl::describe_lists(&reordered, &over_aligned, &references),
            "[{kind:1 size:1000000 flag:2} {kind:3 size:2000000 flag:4}] \
             [{id:5 tag:6} {id:7 tag:8}] \
             [{kind:3 size:2000000 flag:4} {kind:1 size:1000000 flag:2}]"
        );

        // The other direction: Go allocates the list and Rust reads it.
        assert_eq!(
            TestCallImpl::over_aligned_list(),
            [OverAligned { id: 1, tag: 2 }, OverAligned { id: 3, tag: 4 }]
        );
    }

    #[test]
    fn g2r_counter_register_once() {
        // The counter methods are invoked from Go through the g2r bindings;
        // exercise them directly as well.
        let probe = AtomicCounter {
            count: AtomicU64::new(3),
        };
        assert_eq!(probe.incr(2), 5);
        assert_eq!(probe.current(), 5);

        let counter = AtomicCounter {
            count: AtomicU64::new(0),
        };
        G2RCounterImpl::register(counter).unwrap_or_else(|_| panic!("first register must succeed"));

        // The global OnceLock is consumed by the first registration.
        let another = AtomicCounter {
            count: AtomicU64::new(0),
        };
        assert!(G2RCounterImpl::register(another).is_err());
    }
}
