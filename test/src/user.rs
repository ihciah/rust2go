pub mod binding {
    #![allow(warnings)]
    rust2go::r2g_include_binding!();
}

#[derive(rust2go::R2G, Clone)]
pub struct User {
    pub id: u32,
    pub name: String,
    pub age: u8,
}

#[derive(rust2go::R2G, Clone)]
#[allow(dead_code)]
pub struct LoginRequest {
    pub user: User,
    pub password: String,
}

#[derive(rust2go::R2G, Clone)]
pub struct LoginResponse {
    pub succ: bool,
    pub message: String,
    pub token: Vec<u8>,
}

#[derive(rust2go::R2G, Clone)]
#[allow(dead_code)]
pub struct LogoutRequest {
    pub token: Vec<u8>,
    pub user_ids: Vec<u32>,
}

#[derive(rust2go::R2G, Clone)]
pub struct FriendsListRequest {
    pub token: Vec<u8>,
    pub user_ids: Vec<u32>,
}

#[derive(rust2go::R2G, Clone)]
pub struct FriendsListResponse {
    pub users: Vec<User>,
}

#[derive(rust2go::R2G, Clone)]
pub struct PMFriendRequest {
    pub user_id: u32,
    pub token: Vec<u8>,
    pub message: String,
}

#[derive(rust2go::R2G, Clone)]
pub struct PMFriendResponse {
    pub succ: bool,
    pub message: String,
}

#[derive(rust2go::R2G, Clone)]
pub struct Optional {
    pub optional: Option<String>,
}

// Go reads the next two structs with their C layout, which is not the one they
// have in Rust. Here rustc moves `size` to the front.
#[derive(rust2go::R2G, Clone)]
pub struct Reordered {
    pub kind: u8,
    pub size: u32,
    pub flag: u8,
}

// Takes 16 bytes in Rust, but 8 in Go, which does not know the alignment.
#[derive(rust2go::R2G, Clone, Debug, PartialEq)]
#[repr(C, align(16))]
pub struct OverAligned {
    pub id: u32,
    pub tag: u8,
}

/// Supported: snake_case、lowerCamelCase、UpperCamelCase、kebab-case、
/// SHOUTY_SNAKE_CASE、SHOUTY-KEBAB-CASE、Title Case、Train-Case
#[rust2go::r2g_struct_tag(json = "snake_case", yaml = "lowerCamelCase")]
#[allow(non_snake_case)]
#[derive(rust2go::R2G, Clone)]
pub struct PreserveStructAttrsRequest {
    pub UserId: u64,
    pub UserName: String,
}

/// Supported: snake_case、lowerCamelCase、UpperCamelCase、kebab-case、
/// SHOUTY_SNAKE_CASE、SHOUTY-KEBAB-CASE、Title Case、Train-Case
#[rust2go::r2g_struct_tag(json = "snake_case", yaml = "UpperCamelCase")]
#[allow(non_snake_case)]
#[derive(rust2go::R2G, Clone)]
pub struct PreserveStructAttrsResponse {
    pub Success: bool,
}

pub type UserId = u64;

#[derive(rust2go::R2G, Clone)]
pub struct BalanceRequest {
    pub user_id: UserId,
    pub friend_ids: Vec<UserId>,
}

#[derive(rust2go::R2G, Clone)]
pub struct BalanceResponse {
    pub user_id: UserId,
    pub balance: i64,
}

#[rust2go::r2g]
#[allow(clippy::ptr_arg)]
#[allow(dead_code)]
pub trait TestCall {
    #[go_pass_struct]
    fn ping(n: usize) -> usize;
    fn login(req: &LoginRequest) -> LoginResponse;
    fn logout(req: &User);
    async fn add_friends(req: &FriendsListRequest) -> FriendsListResponse;
    #[drop_safe]
    async fn delete_friends(req: FriendsListRequest) -> FriendsListResponse;
    #[drop_safe_ret]
    async fn pm_friend(req: PMFriendRequest) -> PMFriendResponse;
    #[mem]
    async fn multi_param_test(user: &User, message: &String, token: &Vec<u8>) -> LoginResponse;
    #[mem]
    fn oneway_ping(user: &User);
    fn oneway_ping_count() -> usize;
    fn optional_test(optional: Optional) -> Optional;
    fn describe_lists(
        reordered: &Vec<Reordered>,
        over_aligned: &Vec<OverAligned>,
        references: &Vec<&Reordered>,
    ) -> String;
    fn over_aligned_list() -> Vec<OverAligned>;

    async fn preserve_struct_attrs_test(
        data: &PreserveStructAttrsRequest,
    ) -> PreserveStructAttrsResponse;

    fn get_balance(req: &BalanceRequest) -> BalanceResponse;
    #[drop_safe]
    async fn transfer(from: UserId, to: UserId) -> UserId;

    #[cgo_callback]
    fn cgo_login(req: &LoginRequest) -> LoginResponse;
    #[cgo_callback]
    #[drop_safe]
    async fn cgo_add_friends(req: FriendsListRequest) -> FriendsListResponse;
}

/// Stateful g2r trait: all methods take `&self`, so the macro generates a
/// process-wide instance registry. Implement it on your own struct and
/// install it once with `G2RCounterImpl::register(...)`.
#[rust2go::g2r]
pub trait G2RCounter {
    fn incr(&self, by: u64) -> u64;
    fn current(&self) -> u64;
}
