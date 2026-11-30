def prepare(scaler, features, labels):
    features = scaler.fit_transform(features)
    return train_test_split(features, labels, test_size=0.2)
