def split_first(scaler, features, labels):
    x_train, x_test, y_train, y_test = train_test_split(features, labels, test_size=0.2)
    x_train = scaler.fit_transform(x_train)
    return x_train, x_test, y_train, y_test


def different_variable(scaler, other_features, features, labels):
    other_features = scaler.fit_transform(other_features)
    return train_test_split(features, labels, test_size=0.2)
